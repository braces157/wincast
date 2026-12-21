use super::{
    codec::{CMD_SEARCH, MAX_FRAME_BYTES},
    lifecycle::ServiceShared,
    server::handle_pipe_client,
    transport::{PipeIo, send_pipe_request_to},
};
use crate::indexer::arena::{FileArena, FileHit};
use anyhow::bail;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent};
use windows::core::PCWSTR;

use super::*;

#[test]
fn roundtrips_ipc_status_and_search_frames() {
    let st_bytes = encode_status_response(true, 412_500, &['C', 'D']);
    for len in 0..st_bytes.len() {
        assert!(decode_status_response(&st_bytes[..len]).is_none());
    }
    let mut trailing = st_bytes.clone();
    trailing.push(0);
    assert!(decode_status_response(&trailing).is_none());
    let st = decode_status_response(&st_bytes).unwrap();
    assert_eq!(
        st,
        ServiceStatusInfo {
            ready: true,
            indexed_count: 412_500,
            volumes: vec!['C', 'D']
        }
    );

    let req = encode_search_request("ext:rs main", 50);
    for len in 0..req.len() {
        assert!(decode_search_request(&req[..len]).is_none());
    }
    let oversized = "q".repeat(MAX_FRAME_BYTES - 8);
    assert!(encode_search_request(&oversized, 1).is_empty());
    assert_eq!(
        encode_search_request(&oversized[1..], 1).len(),
        MAX_FRAME_BYTES
    );
    assert_eq!(
        decode_search_request(&req),
        Some(("ext:rs main".into(), 50))
    );

    let hits = vec![
        FileHit {
            name: "main.rs".into(),
            path: r"D:\wincast\src\main.rs".into(),
            is_dir: false,
            score: 42_000,
        },
        FileHit {
            name: "src".into(),
            path: r"D:\wincast\src".into(),
            is_dir: true,
            score: 18_500,
        },
    ];
    let resp = encode_search_response(&hits);
    assert_eq!(decode_search_response(&resp), Some(hits));
}

#[test]
fn overlapped_named_pipe_roundtrips_real_request_response() {
    let pipe_name = format!(r"\\.\pipe\WincastNtfsTest_{}", std::process::id());
    let mut arena = FileArena::new();
    let root = arena.add_root(r"D:\", 0, Some(5));
    arena.add_child(root, "needle.rs", false, 0, Some(6), false);

    let shared = Arc::new(ServiceShared::default());
    shared.rescan(|| Ok((arena, vec!['D']))).unwrap();

    let srv_pipe_name = pipe_name.clone();
    let srv_shared = Arc::clone(&shared);
    let ready_sig = Arc::new(AtomicBool::new(false));
    let ready_c = Arc::clone(&ready_sig);

    let srv = thread::spawn(move || {
        let wide = to_wide_null(&srv_pipe_name);
        let ev = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.unwrap();
        let stop = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.unwrap();
        let pipe = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                2,
                16 * 1024,
                16 * 1024,
                500,
                None,
            )
        };
        ready_c.store(true, Ordering::SeqCst);
        for _ in 0..2 {
            let _ = unsafe { ResetEvent(ev) };
            let mut ov = OVERLAPPED {
                hEvent: ev,
                ..Default::default()
            };
            if unsafe { ConnectNamedPipe(pipe, Some(&mut ov)) }.is_err()
                && unsafe { GetLastError() } == ERROR_IO_PENDING
            {
                let mut n = 0u32;
                let _ = unsafe { GetOverlappedResult(pipe, &ov, &mut n, true) };
            }
            handle_pipe_client(pipe, ev, stop, &srv_shared);
            let _ = unsafe { DisconnectNamedPipe(pipe) };
        }
        let _ = unsafe { CloseHandle(pipe) };
        let _ = unsafe { CloseHandle(ev) };
        let _ = unsafe { CloseHandle(stop) };
    });

    while !ready_sig.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(5));
    }
    let st_raw = send_pipe_request_to(&pipe_name, &[CMD_STATUS]).unwrap();
    let st = decode_status_response(&st_raw).unwrap();
    assert!(st.ready && st.indexed_count == 2 && st.volumes == vec!['D']);

    let sr_raw = send_pipe_request_to(&pipe_name, &encode_search_request("needle", 10)).unwrap();
    let hits = decode_search_response(&sr_raw).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, r"D:\needle.rs");

    srv.join().unwrap();
}

#[test]
fn codec_rejects_truncated_hit_count() {
    let hit = FileHit {
        name: "x".into(),
        path: r"C:\x".into(),
        is_dir: false,
        score: 9,
    };
    let mut invalid = hit.clone();
    invalid.name = "a".repeat(65536);
    let frame = encode_search_response(&[invalid, hit.clone()]);
    for n in 0..frame.len() {
        assert_eq!(decode_search_response(&frame[..n]), None);
    }
    assert_eq!(decode_search_response(&frame), Some(vec![hit.clone()]));
    let mut missing = frame;
    missing[1] = 2;
    assert_eq!(decode_search_response(&missing), None);
    assert_eq!(
        decode_search_request(&encode_search_request("x", 1500))
            .unwrap()
            .1,
        1500
    );
    let frame = encode_search_response(&vec![hit; 1500]);
    assert_eq!(decode_search_response(&frame).unwrap().len(), 1500);
    let long = FileHit {
        name: "x".into(),
        path: "x".repeat(65535),
        is_dir: false,
        score: 1,
    };
    let capped = encode_search_response(&vec![long; 70]);
    assert!(capped.len() <= MAX_FRAME_BYTES);
    assert_eq!(decode_search_response(&capped).unwrap().len(), 63);
    assert!(decode_search_response(&vec![1; MAX_FRAME_BYTES + 1]).is_none());
}

#[test]
fn partial_frame_does_not_block_shutdown() {
    use std::io::Write;
    let name = format!(r"\\.\pipe\WincastPartial_{}", std::process::id());
    let wide = to_wide_null(&name);
    let pipe = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            4096,
            500,
            None,
        )
    };
    assert_ne!(pipe, INVALID_HANDLE_VALUE);
    let ev = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.unwrap();
    let stop = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.unwrap();
    let mut client = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(name)
        .unwrap();
    client.write_all(&[8, 0, 0, 0, CMD_SEARCH]).unwrap();
    let signal = stop.0 as isize;
    let stopper = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        unsafe { SetEvent(HANDLE(signal as *mut c_void)) }.unwrap();
    });
    let start = Instant::now();
    let result = PipeIo::new(pipe, ev, Some(stop)).read_frame();
    assert!(result.unwrap_err().to_string().contains("stopped"));
    assert!(start.elapsed() < Duration::from_secs(2));
    stopper.join().unwrap();
    for h in [pipe, ev, stop] {
        unsafe { CloseHandle(h) }.unwrap();
    }
}

#[test]
fn rebuild_failure_reports_unready() {
    let shared = ServiceShared::default();
    let status = || decode_status_response(&shared.status_response()).unwrap();
    shared.rescan(|| Ok((FileArena::new(), vec!['D']))).unwrap();
    assert!(status().ready);
    shared.request_rebuild();
    assert!(!status().ready);
    let result = shared.rescan(|| {
        assert!(!status().ready);
        bail!("scan failed")
    });
    assert!(result.is_err());
    assert_eq!(
        status(),
        ServiceStatusInfo {
            ready: false,
            indexed_count: 0,
            volumes: vec![]
        }
    );
    shared.rescan(|| Ok((FileArena::new(), vec!['C']))).unwrap();
    assert!(status().ready);
}
