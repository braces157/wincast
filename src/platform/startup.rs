use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenUser,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE,
    REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{SHOW_WINDOW_CMD, SW_HIDE, SW_SHOWNORMAL};
use windows::core::{PCWSTR, PWSTR, w};

const RUN_SUBKEY: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE_NAME: windows::core::PCWSTR = w!("Wincast");
const MAX_STARTUP_VALUE_BYTES: u32 = 64 * 1024;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const ELEVATED_STARTUP_TASK_NAME: &str = "WincastElevated";

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

pub fn is_current_process_elevated() -> bool {
    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    };
    let _ = unsafe { CloseHandle(token) };
    ok.is_ok() && elevation.TokenIsElevated != 0
}

fn current_user_sid() -> Option<String> {
    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return None;
    }
    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
    if needed < size_of::<TOKEN_USER>() as u32 {
        let _ = unsafe { CloseHandle(token) };
        return None;
    }
    let mut buf = vec![0u8; needed as usize];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    };
    let _ = unsafe { CloseHandle(token) };
    if ok.is_err() {
        return None;
    }
    // SAFETY: `buf` holds a valid `TOKEN_USER` populated by `GetTokenInformation`.
    let token_user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
    let mut sid_ptr = PWSTR::null();
    if unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_ptr) }.is_err() {
        return None;
    }
    let sid = unsafe { sid_ptr.to_string() }.ok();
    let _ = unsafe { LocalFree(Some(HLOCAL(sid_ptr.0.cast()))) };
    sid
}

pub fn startup_command_for_exe(exe_path: &Path) -> String {
    format!("\"{}\" --background", exe_path.display())
}

pub fn is_launch_at_startup_enabled() -> bool {
    is_run_key_startup_enabled() || is_elevated_startup_task_enabled()
}

fn is_run_key_startup_enabled() -> bool {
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

    let source = crate::core::to_wide_null(command);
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
    set_launch_at_startup_mode(enabled, false)
}

pub fn set_launch_at_startup_mode(enabled: bool, elevated: bool) -> Result<()> {
    if !enabled {
        set_run_key_startup(false)?;
        if elevated_startup_task_exists() {
            if is_current_process_elevated() {
                remove_elevated_startup_task()?;
            } else {
                run_elevated_self_and_wait("--uninstall-elevated-startup")?;
            }
        }
        return Ok(());
    }

    if elevated {
        let exe = std::env::current_exe().context("resolve current executable path")?;
        // Avoid launching two instances at logon.
        set_run_key_startup(false)?;
        if is_current_process_elevated() {
            install_elevated_startup_task(&exe)?;
        } else {
            run_elevated_self_and_wait("--install-elevated-startup")?;
        }
        Ok(())
    } else {
        if elevated_startup_task_exists() {
            if is_current_process_elevated() {
                remove_elevated_startup_task()?;
            } else {
                run_elevated_self_and_wait("--uninstall-elevated-startup")?;
            }
        }
        set_run_key_startup(true)
    }
}

pub fn relaunch_as_admin(sync_elevated_startup: bool) -> Result<()> {
    let args = if sync_elevated_startup {
        "--replace-existing --sync-elevated-startup"
    } else {
        "--replace-existing"
    };
    launch_elevated_self(args, SW_SHOWNORMAL)
}

pub fn relaunch_non_elevated() -> Result<()> {
    let exe = std::env::current_exe().context("resolve current executable path")?;
    let exe_str = exe.to_string_lossy();
    crate::platform::launch::shell_execute_on_monitor(crate::platform::launch::LaunchOptions {
        verb: "open",
        file: &exe_str,
        args: Some("--replace-existing"),
        dir: exe.parent().and_then(|p| p.to_str()),
        target_monitor: 0,
        follow_new_window: false,
    })
}

fn launch_elevated_self(args: &str, show_cmd: SHOW_WINDOW_CMD) -> Result<()> {
    let exe = std::env::current_exe().context("resolve current executable path")?;
    let verb = crate::core::to_wide_null("runas");
    let file = crate::core::to_wide_null(&exe.to_string_lossy());
    let params = crate::core::to_wide_null(args);
    // SAFETY: `verb`, `file`, and `params` are valid NUL-terminated UTF-16 buffers.
    let inst = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            show_cmd,
        )
    };
    if (inst.0 as isize) <= 32 {
        bail!("Administrator elevation was cancelled or failed");
    }
    Ok(())
}

fn run_elevated_self_and_wait(args: &str) -> Result<()> {
    let exe = std::env::current_exe().context("resolve current executable path")?;
    let verb = crate::core::to_wide_null("runas");
    let file = crate::core::to_wide_null(&exe.to_string_lossy());
    let params = crate::core::to_wide_null(args);
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: All pointers in `sei` remain alive across `ShellExecuteExW`.
    if unsafe { ShellExecuteExW(&mut sei) }.is_err() {
        bail!("Administrator elevation was cancelled or failed");
    }
    if sei.hProcess.is_invalid() {
        return Ok(());
    }
    let wait = unsafe { WaitForSingleObject(sei.hProcess, 15_000) };
    let mut exit_code = 1u32;
    let got_code = unsafe { GetExitCodeProcess(sei.hProcess, &mut exit_code) }.is_ok();
    let _ = unsafe { CloseHandle(sei.hProcess) };
    if wait != WAIT_OBJECT_0 {
        bail!("Elevated startup task helper timed out");
    }
    if !got_code || exit_code != 0 {
        bail!("Elevated startup task update failed");
    }
    Ok(())
}

fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn xml_unescape(input: &str) -> String {
    input
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub(crate) fn build_elevated_task_xml(exe_path: &Path, user_sid: Option<&str>) -> String {
    let command = xml_escape(&exe_path.to_string_lossy());
    let trigger_user = user_sid
        .filter(|sid| !sid.is_empty())
        .map(|sid| format!("      <UserId>{}</UserId>\r\n", xml_escape(sid)))
        .unwrap_or_default();
    let principal_user = user_sid
        .filter(|sid| !sid.is_empty())
        .map(|sid| format!("      <UserId>{}</UserId>\r\n", xml_escape(sid)))
        .unwrap_or_default();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n\
<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n\
  <RegistrationInfo>\r\n\
    <Description>Launch Wincast with elevated privileges so global hotkeys and the Windows key work over elevated apps.</Description>\r\n\
  </RegistrationInfo>\r\n\
  <Triggers>\r\n\
    <LogonTrigger>\r\n\
      <Enabled>true</Enabled>\r\n\
{trigger_user}\
    </LogonTrigger>\r\n\
  </Triggers>\r\n\
  <Principals>\r\n\
    <Principal id=\"Author\">\r\n\
{principal_user}\
      <LogonType>InteractiveToken</LogonType>\r\n\
      <RunLevel>HighestAvailable</RunLevel>\r\n\
    </Principal>\r\n\
  </Principals>\r\n\
  <Settings>\r\n\
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\r\n\
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\r\n\
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\r\n\
    <AllowHardTerminate>false</AllowHardTerminate>\r\n\
    <StartWhenAvailable>true</StartWhenAvailable>\r\n\
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\r\n\
    <AllowStartOnDemand>true</AllowStartOnDemand>\r\n\
    <Enabled>true</Enabled>\r\n\
    <Hidden>false</Hidden>\r\n\
    <RunOnlyIfIdle>false</RunOnlyIfIdle>\r\n\
    <WakeToRun>false</WakeToRun>\r\n\
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\r\n\
    <Priority>5</Priority>\r\n\
  </Settings>\r\n\
  <Actions Context=\"Author\">\r\n\
    <Exec>\r\n\
      <Command>{command}</Command>\r\n\
      <Arguments>--background</Arguments>\r\n\
    </Exec>\r\n\
  </Actions>\r\n\
</Task>\r\n"
    )
}

fn decode_schtasks_xml(bytes: &[u8]) -> String {
    let utf16_slice = if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        Some(rest)
    } else if bytes.len() >= 4
        && bytes.len().is_multiple_of(2)
        && bytes[0] == b'<'
        && bytes[1] == 0
    {
        Some(bytes)
    } else {
        None
    };
    if let Some(raw) = utf16_slice {
        let units: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&chunk| u16::from_le_bytes(chunk))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn elevated_task_xml_matches_exe(xml: &str, exe_path: &Path) -> bool {
    if !xml.contains("<RunLevel>HighestAvailable</RunLevel>") {
        return false;
    }
    let Some(start) = xml.find("<Command>") else {
        return false;
    };
    let rest = &xml[start + "<Command>".len()..];
    let Some(end) = rest.find("</Command>") else {
        return false;
    };
    let command = xml_unescape(rest[..end].trim());
    let unquoted = command.trim().trim_matches('"');
    let Some(current) = exe_path.to_str() else {
        return false;
    };
    normalize_path_for_compare(unquoted) == normalize_path_for_compare(current)
}

fn query_elevated_startup_task_xml() -> Option<String> {
    let output = Command::new("schtasks.exe")
        .args(["/Query", "/TN", ELEVATED_STARTUP_TASK_NAME, "/XML"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(decode_schtasks_xml(&output.stdout))
}

fn elevated_startup_task_exists() -> bool {
    query_elevated_startup_task_xml().is_some()
}

pub fn is_elevated_startup_task_enabled() -> bool {
    let Ok(current_exe) = std::env::current_exe() else {
        return false;
    };
    query_elevated_startup_task_xml()
        .is_some_and(|xml| elevated_task_xml_matches_exe(&xml, &current_exe))
}

pub fn install_elevated_startup_task(exe_path: &Path) -> Result<()> {
    let sid = current_user_sid();
    let xml = build_elevated_task_xml(exe_path, sid.as_deref());
    let mut utf16_bytes = Vec::with_capacity(2 + xml.len() * 2);
    utf16_bytes.extend_from_slice(&[0xFF, 0xFE]); // UTF-16 LE BOM expected by schtasks /XML
    for unit in xml.encode_utf16() {
        utf16_bytes.extend_from_slice(&unit.to_le_bytes());
    }

    let tmp_path = std::env::temp_dir().join(format!(
        "wincast-elevated-task-{}.xml",
        std::process::id()
    ));
    std::fs::write(&tmp_path, &utf16_bytes)
        .with_context(|| format!("write task XML to {}", tmp_path.display()))?;

    let output = Command::new("schtasks.exe")
        .args(["/Create", "/F", "/TN", ELEVATED_STARTUP_TASK_NAME, "/XML"])
        .arg(&tmp_path)
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let _ = std::fs::remove_file(&tmp_path);

    let output = output.context("invoke schtasks.exe to create elevated startup task")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(anyhow!("Failed to register elevated startup task: {detail}"));
    }
    let _ = set_run_key_startup(false);
    Ok(())
}

pub fn remove_elevated_startup_task() -> Result<()> {
    let output = Command::new("schtasks.exe")
        .args(["/Delete", "/F", "/TN", ELEVATED_STARTUP_TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("invoke schtasks.exe to delete elevated startup task")?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    if stderr.contains("cannot find") || stderr.contains("does not exist") {
        return Ok(());
    }
    Err(anyhow!(
        "Failed to remove elevated startup task: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

fn set_run_key_startup(enabled: bool) -> Result<()> {
    if enabled {
        let exe = std::env::current_exe().context("resolve current executable path")?;
        let command = startup_command_for_exe(&exe);
        let wide = crate::core::to_wide_null(&command);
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

    #[test]
    fn elevated_task_xml_escapes_paths_sets_highest_runlevel_and_matches_exe() {
        let exe = Path::new(r"C:\Program Files\Win & Cast\wincast.exe");
        let xml = build_elevated_task_xml(exe, Some("S-1-5-21-100-200-1001"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<UserId>S-1-5-21-100-200-1001</UserId>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<Command>C:\\Program Files\\Win &amp; Cast\\wincast.exe</Command>"));
        assert!(xml.contains("<Arguments>--background</Arguments>"));
        assert!(elevated_task_xml_matches_exe(&xml, exe));
        let quoted_xml = xml.replace(
            "<Command>C:\\Program Files\\Win &amp; Cast\\wincast.exe</Command>",
            "<Command>&quot;C:\\Program Files\\Win &amp; Cast\\wincast.exe&quot;</Command>",
        );
        assert!(elevated_task_xml_matches_exe(&quoted_xml, exe));
        assert!(!elevated_task_xml_matches_exe(
            &xml,
            Path::new(r"C:\Other\wincast.exe")
        ));

        let mut utf16 = vec![0xFF, 0xFE];
        for unit in xml.encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode_schtasks_xml(&utf16), xml);
        assert_eq!(decode_schtasks_xml(xml.as_bytes()), xml);
        assert!(current_user_sid().is_some_and(|sid| sid.starts_with("S-1-")));
    }
}
