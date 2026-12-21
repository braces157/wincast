use std::mem::size_of;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE,
    REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::core::w;

const RUN_SUBKEY: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE_NAME: windows::core::PCWSTR = w!("Wincast");
const MAX_STARTUP_VALUE_BYTES: u32 = 64 * 1024;

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

pub fn startup_command_for_exe(exe_path: &Path) -> String {
    format!("\"{}\" --background", exe_path.display())
}

pub fn is_launch_at_startup_enabled() -> bool {
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, None, KEY_READ, &mut hkey) }
        != ERROR_SUCCESS
    {
        return false;
    }
    let _guard = RegKeyGuard(hkey);

    let mut value_type = REG_VALUE_TYPE(0);
    let mut byte_len: u32 = 0;
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            RUN_VALUE_NAME,
            None,
            Some(&mut value_type),
            None,
            Some(&mut byte_len),
        )
    };
    if status != ERROR_SUCCESS || byte_len <= 2 {
        return false;
    }
    if (value_type != REG_SZ && value_type != REG_EXPAND_SZ) || byte_len > MAX_STARTUP_VALUE_BYTES {
        return false;
    }

    let mut buf = vec![0u16; (byte_len as usize).div_ceil(size_of::<u16>())];
    let mut data_len = byte_len;
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            RUN_VALUE_NAME,
            None,
            Some(&mut value_type),
            Some(buf.as_mut_ptr().cast()),
            Some(&mut data_len),
        )
    };
    if status != ERROR_SUCCESS || (value_type != REG_SZ && value_type != REG_EXPAND_SZ) {
        return false;
    }

    let units = (data_len as usize / size_of::<u16>()).min(buf.len());
    let slice = &buf[..units];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let Ok(command) = String::from_utf16(&slice[..end]) else {
        return false;
    };
    let Ok(current_exe) = std::env::current_exe() else {
        return false;
    };
    startup_value_matches_exe(&command, value_type, &current_exe)
}

fn startup_value_matches_exe(command: &str, kind: REG_VALUE_TYPE, exe: &Path) -> bool {
    match kind {
        REG_SZ => startup_command_matches_exe(command, exe),
        REG_EXPAND_SZ => expand_command(command)
            .is_some_and(|expanded| startup_command_matches_exe(&expanded, exe)),
        _ => false,
    }
}

fn expand_command(command: &str) -> Option<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ExpandEnvironmentStringsW(source: *const u16, dest: *mut u16, size: u32) -> u32;
    }

    let source: Vec<_> = command.encode_utf16().chain([0]).collect();
    let mut expanded = vec![0u16; MAX_STARTUP_VALUE_BYTES as usize / size_of::<u16>()];
    // SAFETY: source is NUL terminated and the capacity is in UTF-16 units.
    let written = unsafe {
        ExpandEnvironmentStringsW(
            source.as_ptr(),
            expanded.as_mut_ptr(),
            expanded.len() as u32,
        )
    } as usize;
    if written == 0 || written > expanded.len() {
        return None;
    }
    String::from_utf16(&expanded[..written - 1]).ok()
}

fn startup_command_matches_exe(command: &str, current_exe: &Path) -> bool {
    let Some(exe_path) = extract_command_executable(command) else {
        return false;
    };
    let Some(current) = current_exe.to_str() else {
        return false;
    };
    normalize_path_for_compare(exe_path) == normalize_path_for_compare(current)
}

fn extract_command_executable(command: &str) -> Option<&str> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let path = rest[..end].trim();
        return (!path.is_empty()).then_some(path);
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(end) = lower
        .match_indices(".exe")
        .map(|(idx, _)| idx + ".exe".len())
        .find(|&end| {
            trimmed[end..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace)
        })
    {
        let path = trimmed[..end].trim();
        return (!path.is_empty()).then_some(path);
    }
    let path = trimmed.split_whitespace().next()?;
    (!path.is_empty()).then_some(path)
}

fn normalize_path_for_compare(path: &str) -> String {
    let trimmed = path.trim();
    let without_prefix = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    without_prefix
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

pub fn set_launch_at_startup(enabled: bool) -> Result<()> {
    if enabled {
        let exe = std::env::current_exe().context("resolve current executable path")?;
        let command = startup_command_for_exe(&exe);
        let wide: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = unsafe {
            std::slice::from_raw_parts(
                wide.as_ptr().cast::<u8>(),
                wide.len() * std::mem::size_of::<u16>(),
            )
        };

        let mut hkey = HKEY::default();
        let open_res = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                RUN_SUBKEY,
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            )
        };
        if open_res != ERROR_SUCCESS {
            return Err(anyhow!(
                "RegCreateKeyExW failed for Run key: {:?}",
                open_res
            ));
        }
        let _guard = RegKeyGuard(hkey);

        let set_res = unsafe { RegSetValueExW(hkey, RUN_VALUE_NAME, None, REG_SZ, Some(bytes)) };
        if set_res != ERROR_SUCCESS {
            return Err(anyhow!(
                "RegSetValueExW failed for Wincast startup: {:?}",
                set_res
            ));
        }
        Ok(())
    } else {
        let mut hkey = HKEY::default();
        let open_res = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                RUN_SUBKEY,
                None,
                KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if open_res == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if open_res != ERROR_SUCCESS {
            return Err(anyhow!("RegOpenKeyExW failed for Run key: {:?}", open_res));
        }
        let _guard = RegKeyGuard(hkey);

        let del_res = unsafe { RegDeleteValueW(hkey, RUN_VALUE_NAME) };
        if del_res == ERROR_SUCCESS || del_res == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(anyhow!(
                "RegDeleteValueW failed for Wincast startup: {:?}",
                del_res
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_quoted_background_startup_command() {
        let cmd = startup_command_for_exe(Path::new(r"C:\Program Files\Wincast\wincast.exe"));
        assert_eq!(
            cmd,
            "\"C:\\Program Files\\Wincast\\wincast.exe\" --background"
        );
    }

    #[test]
    fn startup_command_matches_current_exe_case_insensitively() {
        let exe = Path::new(r"C:\Program Files\Wincast\Wincast.exe");
        assert!(startup_command_matches_exe(
            r#""c:\program files\wincast\wincast.exe" --background"#,
            exe
        ));
        assert!(startup_command_matches_exe(
            r"C:\Program Files\Wincast\Wincast.exe --background",
            exe
        ));
        assert!(startup_command_matches_exe(
            r"\\?\C:/Program Files/Wincast/Wincast.exe",
            exe
        ));
        assert!(!startup_command_matches_exe(
            r#""C:\Other\wincast.exe" --background"#,
            exe
        ));
        assert!(!startup_command_matches_exe(
            r#""C:\Program Files\Wincast\wincast.exe.bak" --background"#,
            exe
        ));
        assert!(!startup_command_matches_exe("", exe));
    }

    #[test]
    fn startup_parser_edge_cases() {
        assert_eq!(
            extract_command_executable(r#""C:\wincast.exe --flag"#),
            None
        );
        assert_eq!(
            extract_command_executable(r#""%APPDATA%\Wincast.exe" --background"#),
            Some(r"%APPDATA%\Wincast.exe")
        );
        assert!(startup_command_matches_exe(
            r#""\\?\C:\test.exe\Wincast.exe" --other foo.exe"#,
            Path::new(r"C:\test.exe\Wincast.exe")
        ));
        assert_eq!(
            extract_command_executable(r"C:\wincast.EXE --run app.exe"),
            Some(r"C:\wincast.EXE")
        );
    }

    #[test]
    fn only_expandable_registry_values_expand_variables() {
        let root = std::env::var_os("SystemRoot").unwrap();
        let exe = Path::new(&root).join("Wincast.exe");
        let command = r#""%SystemRoot%\Wincast.exe" --background"#;
        assert!(startup_value_matches_exe(command, REG_EXPAND_SZ, &exe));
        assert!(!startup_value_matches_exe(command, REG_SZ, &exe));
    }

    #[test]
    fn unquoted_exe_requires_a_token_boundary() {
        let exe = Path::new(r"C:\cache.exe\Wincast.exe");
        assert!(startup_command_matches_exe(
            r"C:\cache.exe\Wincast.exe --background",
            exe
        ));
        assert!(!startup_command_matches_exe(
            r"C:\wincast.exe.bak --background",
            Path::new(r"C:\wincast.exe")
        ));
    }
}
