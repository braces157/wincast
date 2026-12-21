use super::{NTFS_SERVICE_DISPLAY, NTFS_SERVICE_NAME, to_wide_null};
use anyhow::{Context, Result, bail};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::System::Services::{
    ChangeServiceConfigW, CloseServiceHandle, ControlService, CreateServiceW, DeleteService,
    OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_HANDLE, SC_MANAGER_ALL_ACCESS,
    SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONTROL_STOP, SERVICE_ERROR_NORMAL,
    SERVICE_STATUS, SERVICE_STOPPED, SERVICE_WIN32_OWN_PROCESS, StartServiceW,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::PCWSTR;

const LEGACY_SERVICE_NAME: &str = "TinycastNtfsIndex";

struct OwnedScHandle(SC_HANDLE);

impl OwnedScHandle {
    fn new(handle: SC_HANDLE) -> Self {
        Self(handle)
    }

    fn raw(&self) -> SC_HANDLE {
        self.0
    }
}

impl Drop for OwnedScHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: This guard exclusively owns the service handle.
            let _ = unsafe { CloseServiceHandle(self.0) };
        }
    }
}

pub fn launch_elevated_service_action(install: bool) -> Result<()> {
    let exe = std::env::current_exe().context("resolve current executable path")?;
    let flag = if install {
        "--install-ntfs-service"
    } else {
        "--uninstall-ntfs-service"
    };
    let verb = to_wide_null("runas");
    let file = to_wide_null(&exe.to_string_lossy());
    let params = to_wide_null(flag);
    // SAFETY: `verb`, `file`, and `params` are valid NUL-terminated UTF-16 strings.
    let inst = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_HIDE,
        )
    };
    if (inst.0 as isize) <= 32 {
        bail!("UAC elevation was cancelled or failed");
    }
    Ok(())
}

pub fn installed_service_exe_path() -> PathBuf {
    let base = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    base.join("Wincast").join("wincast-ntfs-service.exe")
}

fn stop_service_and_wait(svc: SC_HANDLE) {
    let mut status = SERVICE_STATUS::default();
    let _ = unsafe { ControlService(svc, SERVICE_CONTROL_STOP, &mut status) };
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if unsafe { QueryServiceStatus(svc, &mut status) }.is_ok()
            && status.dwCurrentState == SERVICE_STOPPED
        {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

pub fn install_and_start_service() -> Result<()> {
    let src_exe = std::env::current_exe().context("resolve executable path")?;
    let dest_exe = installed_service_exe_path();
    let scm = OwnedScHandle::new(
        unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
            .context("OpenSCManagerW failed (run as Administrator)")?,
    );

    let legacy_name = to_wide_null(LEGACY_SERVICE_NAME);
    if let Ok(legacy) =
        unsafe { OpenServiceW(scm.raw(), PCWSTR(legacy_name.as_ptr()), SERVICE_ALL_ACCESS) }
    {
        let legacy = OwnedScHandle::new(legacy);
        stop_service_and_wait(legacy.raw());
        let _ = unsafe { DeleteService(legacy.raw()) };
    }

    let svc_name = to_wide_null(NTFS_SERVICE_NAME);
    let existing =
        unsafe { OpenServiceW(scm.raw(), PCWSTR(svc_name.as_ptr()), SERVICE_ALL_ACCESS) }
            .ok()
            .map(OwnedScHandle::new);
    if let Some(svc) = &existing {
        stop_service_and_wait(svc.raw());
    }

    if let Some(parent) = dest_exe.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    if src_exe != dest_exe {
        std::fs::copy(&src_exe, &dest_exe)
            .with_context(|| format!("copy {} to {}", src_exe.display(), dest_exe.display()))?;
    }

    let bin_w = to_wide_null(&format!("\"{}\" --ntfs-service", dest_exe.display()));
    let display = to_wide_null(NTFS_SERVICE_DISPLAY);
    let svc = match existing {
        Some(svc) => {
            unsafe {
                ChangeServiceConfigW(
                    svc.raw(),
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(bin_w.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR(display.as_ptr()),
                )
            }
            .context("ChangeServiceConfigW failed")?;
            svc
        }
        None => OwnedScHandle::new(
            unsafe {
                CreateServiceW(
                    scm.raw(),
                    PCWSTR(svc_name.as_ptr()),
                    PCWSTR(display.as_ptr()),
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(bin_w.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                )
            }
            .context("CreateServiceW failed")?,
        ),
    };

    let _ = unsafe { StartServiceW(svc.raw(), None) };
    Ok(())
}

pub fn uninstall_service() -> Result<()> {
    let scm = OwnedScHandle::new(
        unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
            .context("OpenSCManagerW failed (run as Administrator)")?,
    );
    let svc_name = to_wide_null(NTFS_SERVICE_NAME);
    if let Ok(svc) =
        unsafe { OpenServiceW(scm.raw(), PCWSTR(svc_name.as_ptr()), SERVICE_ALL_ACCESS) }
    {
        let svc = OwnedScHandle::new(svc);
        stop_service_and_wait(svc.raw());
        let _ = unsafe { DeleteService(svc.raw()) };
    }
    let dest = installed_service_exe_path();
    let _ = std::fs::remove_file(&dest);
    if let Some(dir) = dest.parent() {
        let _ = std::fs::remove_dir(dir);
    }
    Ok(())
}
