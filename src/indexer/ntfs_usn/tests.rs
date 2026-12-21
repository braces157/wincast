use super::apply::apply_paired_rename;
use crate::indexer::arena::FileArena;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::Ioctl::{USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE};

use super::*;

fn build_usn_v2(
    frn: u64,
    parent_frn: u64,
    usn: i64,
    reason: u32,
    attrs: u32,
    name: &str,
) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let name_bytes = units.len() * 2;
    let rec_len = (60 + name_bytes + 7) & !7;
    let mut buf = vec![0u8; rec_len];
    buf[0..4].copy_from_slice(&(rec_len as u32).to_le_bytes());
    buf[4..6].copy_from_slice(&2u16.to_le_bytes());
    buf[8..16].copy_from_slice(&frn.to_le_bytes());
    buf[16..24].copy_from_slice(&parent_frn.to_le_bytes());
    buf[24..32].copy_from_slice(&usn.to_le_bytes());
    buf[40..44].copy_from_slice(&reason.to_le_bytes());
    buf[52..56].copy_from_slice(&attrs.to_le_bytes());
    buf[56..58].copy_from_slice(&(name_bytes as u16).to_le_bytes());
    buf[58..60].copy_from_slice(&60u16.to_le_bytes());
    for (i, u) in units.into_iter().enumerate() {
        buf[60 + i * 2..60 + i * 2 + 2].copy_from_slice(&u.to_le_bytes());
    }
    buf
}

#[test]
fn parses_usn_v2_records_and_applies_create_rename_delete() {
    let mut raw = Vec::new();
    raw.extend_from_slice(&build_usn_v2(
        10,
        5,
        100,
        USN_REASON_FILE_CREATE,
        FILE_ATTRIBUTE_DIRECTORY.0,
        "Dev",
    ));
    raw.extend_from_slice(&build_usn_v2(
        11,
        10,
        108,
        USN_REASON_FILE_CREATE,
        0,
        "app.rs",
    ));
    let recs = parse_usn_records_v2(&raw);
    assert_eq!(recs.len(), 2);
    assert!(recs[0].is_dir() && recs[0].name == "Dev");
    assert!(!recs[1].is_dir() && recs[1].name == "app.rs");

    let mut arena = FileArena::new();
    arena.add_root(r"C:\", 0, Some(5));
    for r in &recs {
        apply_usn_record(&mut arena, 0, r);
    }
    assert_eq!(
        arena.search("app.rs", 10, || false)[0].path,
        r"C:\Dev\app.rs"
    );

    let del = parse_usn_records_v2(&build_usn_v2(
        11,
        10,
        120,
        USN_REASON_FILE_DELETE,
        0,
        "app.rs",
    ));
    apply_usn_record(&mut arena, 0, &del[0]);
    assert!(arena.search("app.rs", 10, || false).is_empty());
}

#[test]
fn directory_move_from_excluded_parent_preserves_kind_and_frn() {
    let mut arena = FileArena::new();
    arena.add_root(r"C:\", 0, Some(5));
    apply_paired_rename(
        &mut arena,
        0,
        17,
        999,
        "old",
        5,
        "moved",
        FILE_ATTRIBUTE_DIRECTORY.0,
        true,
    );
    let id = arena.get_frn(0, 17).unwrap();
    assert_eq!(arena.reconstruct_path(id), r"C:\moved");
    assert!(arena.search("folder:moved", 1, || false)[0].is_dir);
    let child = arena.upsert_by_frn(0, 18, 17, "child", false);
    assert_eq!(arena.reconstruct_path(child), r"C:\moved\child");
}

#[test]
fn rejects_malformed_usn_and_notify_records() {
    use crate::indexer::walker::parse_notify_buffer;
    let record = build_usn_v2(10, 5, 1, USN_REASON_FILE_CREATE, 0, "a");
    for n in 0..record.len() {
        assert!(parse_usn_records_v2(&record[..n]).is_empty());
    }
    for (field, bad) in [
        (0, 59u16),
        (0, 65),
        (4, 3),
        (56, 3),
        (56, 6),
        (58, 58),
        (58, 61),
    ] {
        let mut corrupt = record.clone();
        corrupt[field..field + 2].copy_from_slice(&bad.to_le_bytes());
        assert!(parse_usn_records_v2(&[&record[..], &corrupt].concat()).is_empty());
    }

    let notify = [0u8, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, b'x', 0, 0, 0];
    for n in 0..14 {
        assert!(parse_notify_buffer(&notify[..n]).is_empty());
    }
    for (field, bad) in [(0, 4), (0, 12), (0, 15), (0, 16), (0, 32), (8, 3), (8, 6)] {
        let mut corrupt = notify;
        corrupt[field] = bad;
        assert!(parse_notify_buffer(&corrupt).is_empty());
    }
}
