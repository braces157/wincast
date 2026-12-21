use anyhow::{Context, Result, anyhow};
use std::ffi::c_void;
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_GENERIC_READ,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
    GetFileInformationByHandle, GetLogicalDrives, GetVolumeInformationW, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{FSCTL_QUERY_USN_JOURNAL, USN_JOURNAL_DATA_V0};
use windows::core::PCWSTR;

const DRIVE_FIXED: u32 = 3;

pub fn discover_ntfs_volumes() -> Vec<char> {
    let mut out = Vec::new();
    let mask = unsafe { GetLogicalDrives() };
    for bit in 0..26u8 {
        if (mask & (1u32 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit) as char;
        let root = to_wide_null(&format!("{letter}:\\"));
        // SAFETY: `root` is NUL-terminated UTF-16.
        if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != DRIVE_FIXED {
            continue;
        }
        let mut fs_name = [0u16; 32];
        let ok = unsafe {
            GetVolumeInformationW(
                PCWSTR(root.as_ptr()),
                None,
                None,
                None,
                None,
                Some(&mut fs_name),
            )
        };
        if ok.is_ok() {
            let len = fs_name
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(fs_name.len());
            let fs = String::from_utf16_lossy(&fs_name[..len]);
            if fs.eq_ignore_ascii_case("NTFS") {
                out.push(letter);
            }
        }
    }
    out
}

pub(super) fn open_volume_handle(letter: char) -> Result<HANDLE> {
    let path = to_wide_null(&format!(r"\\.\{letter}:"));
    // SAFETY: `path` is a valid NUL-terminated UTF-16 volume device path.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .with_context(|| format!(r"open volume \\.\{letter}:"))?;
    if handle == INVALID_HANDLE_VALUE {
        return Err(anyhow!(r"invalid handle for \\.\{letter}:"));
    }
    Ok(handle)
}

pub(super) fn query_usn_journal(vol_handle: HANDLE) -> Result<USN_JOURNAL_DATA_V0> {
    let mut journal = USN_JOURNAL_DATA_V0::default();
    let mut bytes_returned = 0u32;
    // SAFETY: `journal` is valid writable storage for `USN_JOURNAL_DATA_V0`.
    unsafe {
        DeviceIoControl(
            vol_handle,
            FSCTL_QUERY_USN_JOURNAL,
            None,
            0,
            Some(&mut journal as *mut USN_JOURNAL_DATA_V0 as *mut c_void),
            std::mem::size_of::<USN_JOURNAL_DATA_V0>() as u32,
            Some(&mut bytes_returned),
            None,
        )
    }
    .context("FSCTL_QUERY_USN_JOURNAL failed")?;
    Ok(journal)
}

pub(super) fn query_root_frn(letter: char) -> Option<u64> {
    let root = to_wide_null(&format!("{letter}:\\"));
    // SAFETY: Opens directory handle with `FILE_FLAG_BACKUP_SEMANTICS` to read its file index.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(root.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .ok()?;
    let _guard = OwnedHandle(handle);
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle, &mut info) }.ok()?;
    Some((u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow))
}

pub(super) struct OwnedHandle(pub(super) HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Handle is uniquely owned by this guard.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
