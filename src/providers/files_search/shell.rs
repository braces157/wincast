use anyhow::{Context, Result, anyhow};
use std::path::Path;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_SILENT, ILCreateFromPathW, ILFree,
    SHFILEOPSTRUCTW, SHFileOperationW, SHOpenFolderAndSelectItems,
};
use windows::core::PCWSTR;

use crate::platform::launch::{
    LaunchOptions, find_executable_on_path, follow_external_launch_onto_monitor,
    shell_execute_on_monitor, snapshot_before_external_launch,
};

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn reveal_path_in_explorer(path: &Path, target_monitor: isize) -> Result<()> {
    let before = snapshot_before_external_launch(target_monitor);
    let wide = to_wide_null(&path.to_string_lossy());
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let pidl = unsafe { ILCreateFromPathW(PCWSTR(wide.as_ptr())) };
    let ok = !pidl.is_null() && {
        let r = unsafe { SHOpenFolderAndSelectItems(pidl, None, 0) }.is_ok();
        unsafe { ILFree(Some(pidl as *const _)) };
        r
    };
    if hr.is_ok() {
        unsafe { CoUninitialize() };
    }
    if ok {
        follow_external_launch_onto_monitor(target_monitor, before);
        return Ok(());
    }
    let arg = format!("/select,\"{}\"", path.display());
    shell_execute_on_monitor(LaunchOptions {
        verb: "open",
        file: "explorer.exe",
        args: Some(&arg),
        dir: None,
        target_monitor,
        follow_new_window: true,
    })
}

pub(super) fn open_terminal_in_dir(dir: &Path, target_monitor: isize) -> Result<()> {
    let dir_str = dir.to_string_lossy().to_string();
    if let Some(wt_path) = find_executable_on_path("wt.exe") {
        let wt_str = wt_path.to_string_lossy().to_string();
        let wt_args = format!("-d \"{dir_str}\"");
        if shell_execute_on_monitor(LaunchOptions {
            verb: "open",
            file: &wt_str,
            args: Some(&wt_args),
            dir: Some(&dir_str),
            target_monitor,
            follow_new_window: true,
        })
        .is_ok()
        {
            return Ok(());
        }
    }
    shell_execute_on_monitor(LaunchOptions {
        verb: "open",
        file: "cmd.exe",
        args: None,
        dir: Some(&dir_str),
        target_monitor,
        follow_new_window: true,
    })
    .with_context(|| format!("failed to launch terminal in {dir_str}"))
}

pub(super) fn move_to_recycle_bin(path: &Path) -> Result<()> {
    let wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain([0, 0])
        .collect();
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(wide.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_SILENT.0) as u16,
        ..Default::default()
    };
    let rc = unsafe { SHFileOperationW(&mut op) };
    check_trash_result(path, rc, op.fAnyOperationsAborted.as_bool())
}

pub(super) fn check_trash_result(path: &Path, rc: i32, aborted: bool) -> Result<()> {
    if aborted {
        return Err(anyhow!(
            "Move to Recycle Bin cancelled for {}",
            path.display()
        ));
    }
    if rc != 0 {
        return Err(anyhow!("SHFileOperationW failed with code {rc}"))
            .with_context(|| format!("trash {}", path.display()));
    }
    Ok(())
}
