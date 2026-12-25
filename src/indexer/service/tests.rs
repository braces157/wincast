use super::{
    codec::{CMD_SEARCH, MAX_FRAME_BYTES},
    install::once_free,
    lifecycle::{MAX_BACKLOG, ServiceShared},
    server::handle_pipe_client,
    transport::{PipeIo, send_pipe_request_to},
};
use crate::indexer::arena::FileHit;
use crate::indexer::ntfs_usn::tests::{Fake, FakeDisks, ROOT};
use std::collections::BTreeSet;
use std::ffi::c_void;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, PIPE_ACCESS_DUPLEX,
};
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
    let disk = Fake::new();
    disk.disk().create(ROOT, "needle.rs", 0, 0);
    let shared = Arc::new(service(&[&disk], None));
    shared.scan(&AtomicBool::new(false)).unwrap();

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
    assert!(st.ready && st.indexed_count == 2 && st.volumes == vec!['C']);

    let sr_raw = send_pipe_request_to(&pipe_name, &encode_search_request("needle", 10)).unwrap();
    let hits = decode_search_response(&sr_raw).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, r"C:\needle.rs");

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

/// A service for disks whose letters go up from C.
fn service(disks: &[&Fake], path: Option<&Path>) -> ServiceShared {
    let disks = disks.iter().map(|&disk| disk.clone());
    let disks = FakeDisks(('C'..).zip(disks).collect());
    let shared = ServiceShared::new(Box::new(disks), path.map(Path::to_owned)).unwrap();
    shared.look_for_drives();
    shared
}

fn status(shared: &ServiceShared) -> ServiceStatusInfo {
    decode_status_response(&shared.status_response()).unwrap()
}

/// Everything the service finds, compared with what is on the disk.
fn assert_up_to_date(shared: &ServiceShared, disk: &Fake) {
    let hits = shared.search("!|", 10_000, || false).unwrap();
    let hits: BTreeSet<String> = hits.into_iter().map(|hit| hit.path).collect();
    let mut expected = disk.disk().paths();
    expected.insert(r"C:\".into());
    assert_eq!(hits, expected);
}

const DIR: u32 = FILE_ATTRIBUTE_DIRECTORY.0;

#[test]
fn searches_see_the_latest_changes_and_never_wait_for_a_scan() {
    let (disk, run) = (Fake::new(), AtomicBool::new(false));
    let shared = service(&[&disk], None);
    assert!(!status(&shared).ready);
    assert!(shared.search("a", 5, || false).is_none());
    disk.disk().is_broken = true;
    assert!(shared.scan(&run).is_err());
    assert!(!status(&shared).ready);
    disk.disk().is_broken = false;
    let folder = disk.disk().create(ROOT, "folder", DIR, 0);
    shared.scan(&run).unwrap();
    assert!(status(&shared).ready && status(&shared).volumes == ['C']);
    assert_eq!(status(&shared).indexed_count, 2);
    for name in ["one", "two", "three"] {
        disk.disk().create(folder, name, 0, 0);
        assert_up_to_date(&shared, &disk);
    }
    // The old index stays when a new scan fails or is stopped.
    shared.request_rebuild();
    assert!(shared.scan(&AtomicBool::new(true)).is_err());
    assert_up_to_date(&shared, &disk);
    disk.disk().is_broken = true;
    assert!(shared.scan(&run).is_err());
    assert_eq!(shared.search("one", 5, || false).unwrap().len(), 1);
    disk.disk().is_broken = false;
    disk.disk().delete(folder);
    assert_up_to_date(&shared, &disk);
}

#[test]
fn the_next_start_goes_on_where_the_last_one_ended() {
    let (disk, run) = (Fake::new(), AtomicBool::new(false));
    let path = std::env::temp_dir().join(format!("wincast-service-{}.bin", std::process::id()));
    let written = || std::fs::metadata(&path).unwrap().modified().unwrap();
    let start = || {
        let shared = service(&[&disk], Some(&path));
        shared.open_saved();
        shared
    };
    let shared = start();
    assert!(!status(&shared).ready);
    let folder = disk.disk().create(ROOT, "folder", DIR, 0);
    for _ in 0..2 {
        // The file is in use the second time, and is replaced all the same.
        shared.scan(&run).unwrap();
        assert_up_to_date(&shared, &disk);
    }
    let first = written();
    disk.disk().create(folder, "while it runs", 0, 0);
    assert_up_to_date(&shared, &disk);
    assert!(shared.look_after_index());
    shared.save_for_next_start();
    assert!(!status(&shared).ready);
    // So little is read again from the journal.
    assert_eq!(written(), first);
    disk.disk().create(folder, "while it is stopped", 0, 0);
    let shared = start();
    assert!(status(&shared).ready);
    assert_up_to_date(&shared, &disk);

    // After a lot has happened the index is saved again.
    disk.disk().create(folder, "without a search", 0, 0);
    assert!(shared.look_after_index());
    assert_eq!(status(&shared).indexed_count, 4);
    disk.disk().write_elsewhere(MAX_BACKLOG as i64);
    assert!(shared.look_after_index());
    assert_eq!(status(&shared).indexed_count, 5);
    shared.save_for_next_start();
    assert!(written() > first);
    disk.disk().forget_journal();
    disk.disk().create(folder, "last", 0, 0);
    let shared = start();
    assert_up_to_date(&shared, &disk);
    shared.save_for_next_start();

    std::fs::write(&path, b"not an index").unwrap();
    // The computer lost power while a file like this was written.
    let name = path.file_name().unwrap().to_str().unwrap();
    let unfinished = path.with_file_name(format!(".{name}.1234.5.tmp"));
    std::fs::write(&unfinished, b"part of an index").unwrap();
    assert!(!status(&start()).ready);
    assert!(!unfinished.exists() && path.exists());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn after_changes_were_lost_the_disks_are_read_again_but_not_all_the_time() {
    let (disk, run) = (Fake::new(), AtomicBool::new(false));
    let shared = service(&[&disk], None);
    disk.disk().create(ROOT, "old", 0, 0);
    shared.scan(&run).unwrap();
    assert!(!shared.needs_scan());
    disk.disk().create(ROOT, "missed", 0, 0);
    disk.disk().forget_journal();
    disk.disk().create(ROOT, "new", 0, 0);
    disk.disk().journal_id += 1;
    for _ in 0..2 {
        assert_eq!(shared.search("old", 5, || false).unwrap().len(), 1);
        // The last scan was only a moment ago.
        assert!(shared.look_after_index() && !shared.needs_scan());
    }
    shared.allow_next_scan();
    assert!(shared.needs_scan());
    shared.scan(&run).unwrap();
    assert!(!shared.needs_scan());
    assert_up_to_date(&shared, &disk);
    shared.request_rebuild();
    assert!(shared.needs_scan());
}

#[test]
fn a_drive_that_comes_or_goes_is_noticed() {
    let (disk, external, run) = (Fake::new(), Fake::new(), AtomicBool::new(false));
    disk.disk().create(ROOT, "on the disk", 0, 0);
    external.disk().create(ROOT, "somewhere else", 0, 0);
    external.disk().is_unplugged = true;
    let shared = service(&[&disk, &external], None);
    let find = |query| shared.search(query, 5, || false).unwrap().len();
    shared.scan(&run).unwrap();
    assert_eq!((find("disk"), find("else")), (1, 0));

    external.disk().is_unplugged = false;
    shared.look_for_drives();
    assert!(!shared.needs_scan());
    shared.allow_next_scan();
    assert!(shared.needs_scan());
    shared.scan(&run).unwrap();
    assert_eq!((find("disk"), find("else")), (1, 1));
    assert_eq!(status(&shared).volumes, ['C', 'D']);

    // It comes back before the disks are read again, so its journal is enough.
    shared.allow_next_scan();
    external.disk().is_unplugged = true;
    shared.look_for_drives();
    assert!(shared.needs_scan() && shared.look_after_index());
    external.disk().create(ROOT, "or else", 0, 0);
    external.disk().is_unplugged = false;
    shared.look_for_drives();
    assert!(!shared.needs_scan());
    assert_eq!((find("disk"), find("else")), (1, 2));
}

#[test]
fn a_program_is_replaced_as_soon_as_its_process_has_ended() {
    let folder = std::env::temp_dir().join(format!("wincast-install-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let (old, new) = (folder.join("service.exe"), folder.join("service.new"));
    std::fs::write(&old, "old").unwrap();
    std::fs::write(&new, "new").unwrap();
    let in_use = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(&old)
        .unwrap();
    assert!(std::fs::rename(&new, &old).is_err());
    let process = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        drop(in_use);
    });
    once_free(|| std::fs::rename(&new, &old)).unwrap();
    process.join().unwrap();
    assert_eq!(std::fs::read(&old).unwrap(), b"new");
    // Nothing to wait for when there is no file.
    let started = Instant::now();
    assert!(once_free(|| std::fs::remove_file(&new)).is_err());
    assert!(started.elapsed() < Duration::from_secs(1));
    std::fs::remove_dir_all(folder).unwrap();
}
