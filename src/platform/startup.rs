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
    value_type == REG_SZ || value_type == REG_EXPAND_SZ
}

pub fn set_launch_at_startup(enabled: bool) -> Result<()> {
    if enabled {
        let exe = std::env::current_exe().context("resolve current executable path")?;
        let command = startup_command_for_exe(&exe);
        let wide: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = unsafe {
            std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * std::mem::size_of::<u16>())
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
            return Err(anyhow!("RegCreateKeyExW failed for Run key: {:?}", open_res));
        }
        let _guard = RegKeyGuard(hkey);

        let set_res = unsafe { RegSetValueExW(hkey, RUN_VALUE_NAME, None, REG_SZ, Some(bytes)) };
        if set_res != ERROR_SUCCESS {
            return Err(anyhow!("RegSetValueExW failed for Wincast startup: {:?}", set_res));
        }
        Ok(())
    } else {
        let mut hkey = HKEY::default();
        let open_res = unsafe {
            RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, None, KEY_SET_VALUE, &mut hkey)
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
            Err(anyhow!("RegDeleteValueW failed for Wincast startup: {:?}", del_res))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_quoted_background_startup_command() {
        let cmd = startup_command_for_exe(Path::new(r"C:\Program Files\Wincast\wincast.exe"));
        assert_eq!(cmd, "\"C:\\Program Files\\Wincast\\wincast.exe\" --background");
    }
}
