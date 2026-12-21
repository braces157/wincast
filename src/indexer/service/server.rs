use super::{
    NTFS_PIPE_NAME,
    codec::{CMD_REBUILD, CMD_SEARCH, CMD_STATUS, decode_search_request, encode_search_response},
    lifecycle::{ServicePhase, ServiceShared, ntfs_indexer_lifecycle},
    to_wide_null,
    transport::PipeIo,
};
use anyhow::Result;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, HLOCAL,
    INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CreateEventW, INFINITE, ResetEvent, WaitForMultipleObjects,
};
use windows::core::PCWSTR;

struct OwnedLocal(HLOCAL);

impl Drop for OwnedLocal {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: This guard exclusively owns the LocalAlloc-allocated block.
            let _ = unsafe { LocalFree(Some(self.0)) };
        }
    }
}

pub(super) fn run_ntfs_pipe_server(stop: Arc<AtomicBool>, stop_event: HANDLE) -> Result<()> {
    let shared = Arc::new(ServiceShared::default());

    let indexer_shared = Arc::clone(&shared);
    let indexer_stop = Arc::clone(&stop);
    let indexer_thread = thread::spawn(move || {
        ntfs_indexer_lifecycle(indexer_shared, indexer_stop);
    });

    // SDDL: Authenticated Users get read/write pipe connect; LocalSystem & Admins get full control.
    let sddl = to_wide_null("D:(A;;GRGW;;;AU)(A;;GA;;;SY)(A;;GA;;;BA)");
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let sd_ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .is_ok();
    let _sd_guard = sd_ok.then(|| OwnedLocal(HLOCAL(sd.0)));

    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };

    let pipe_name = to_wide_null(NTFS_PIPE_NAME);
    let connect_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }?;

    let mut pipe = INVALID_HANDLE_VALUE;
    while !stop.load(Ordering::Relaxed) {
        if pipe == INVALID_HANDLE_VALUE {
            // SAFETY: Creates a persistent local-only duplex named pipe with explicit DACL when available.
            pipe = unsafe {
                CreateNamedPipeW(
                    PCWSTR(pipe_name.as_ptr()),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    8,
                    64 * 1024,
                    64 * 1024,
                    500,
                    sd_ok.then_some(&sa as *const SECURITY_ATTRIBUTES),
                )
            };
            if pipe == INVALID_HANDLE_VALUE {
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        }

        let _ = unsafe { ResetEvent(connect_event) };
        let mut overlapped = OVERLAPPED {
            hEvent: connect_event,
            ..Default::default()
        };
        let connected = match unsafe { ConnectNamedPipe(pipe, Some(&mut overlapped)) } {
            Ok(()) => true,
            Err(_) => match unsafe { GetLastError() } {
                ERROR_PIPE_CONNECTED => true,
                ERROR_IO_PENDING => {
                    let handles = [connect_event, stop_event];
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if wait == WAIT_OBJECT_0 {
                        let mut transferred = 0u32;
                        unsafe { GetOverlappedResult(pipe, &overlapped, &mut transferred, false) }
                            .is_ok()
                    } else {
                        let _ = unsafe { CancelIoEx(pipe, Some(&overlapped)) };
                        let mut transferred = 0u32;
                        let _ = unsafe {
                            GetOverlappedResult(pipe, &overlapped, &mut transferred, true)
                        };
                        false
                    }
                }
                _ => {
                    let _ = unsafe { CloseHandle(pipe) };
                    pipe = INVALID_HANDLE_VALUE;
                    false
                }
            },
        };

        if connected && !stop.load(Ordering::Relaxed) {
            handle_pipe_client(pipe, connect_event, stop_event, &shared);
            let _ = unsafe { DisconnectNamedPipe(pipe) };
        }
    }

    if pipe != INVALID_HANDLE_VALUE {
        let _ = unsafe { CloseHandle(pipe) };
    }
    let _ = unsafe { CloseHandle(connect_event) };
    let _ = indexer_thread.join();
    Ok(())
}

pub(super) fn handle_pipe_client(
    pipe: HANDLE,
    io_event: HANDLE,
    stop: HANDLE,
    shared: &ServiceShared,
) {
    let io = PipeIo::new(pipe, io_event, Some(stop));
    let Ok(req) = io.read_frame() else {
        return;
    };
    let Some(&cmd) = req.first() else {
        return;
    };
    let resp = match cmd {
        CMD_STATUS => shared.status_response(),
        CMD_SEARCH => {
            let Some((query, limit)) = decode_search_request(&req) else {
                return;
            };
            let Ok(phase) = shared.phase.read() else {
                return;
            };
            if !matches!(*phase, ServicePhase::Ready(_)) {
                // A client may still have cached a previously ready status.
                vec![0]
            } else {
                let Ok(arena) = shared.arena.read() else {
                    return;
                };
                let hits = arena.search(&query, limit as usize, || io.cancelled());
                encode_search_response(&hits)
            }
        }
        CMD_REBUILD => {
            shared.request_rebuild();
            vec![1u8]
        }
        _ => vec![0u8],
    };
    if io.write_frame(&resp).is_ok() {
        // One request per connection. Wait for the client to read and close before
        // disconnecting, without a synchronous flush that can block indefinitely.
        let _ = io.read_exact(&mut [0]);
    }
}
