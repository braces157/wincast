use super::UsnRecord;
use crate::indexer::arena::FileArena;
use crate::indexer::walker::should_skip_walk_entry_with_excludes;
use windows::Win32::System::Ioctl::{
    USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE, USN_REASON_RENAME_NEW_NAME,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_paired_rename(
    arena: &mut FileArena,
    volume_id: u8,
    frn: u64,
    old_parent_frn: u64,
    old_name: &str,
    new_parent_frn: u64,
    new_name: &str,
    attributes: u32,
    is_dir: bool,
) {
    let skip_new = new_name.is_empty()
        || new_name == "."
        || new_name == ".."
        || new_name.starts_with('$')
        || !arena.contains_frn(volume_id, new_parent_frn)
        || should_skip_walk_entry_with_excludes(new_name, attributes, is_dir, &[]);
    if skip_new {
        if !arena.remove_by_frn(volume_id, frn) && !is_dir {
            arena.remove_by_parent_frn_and_name(volume_id, old_parent_frn, old_name);
        }
        return;
    }
    // Only bulk-loaded files lack an FRN mapping. A directory entering the
    // indexed tree needs a mapping even if its old parent was never indexed.
    if is_dir
        || !arena.rename_file_by_parent_frn(
            volume_id,
            old_parent_frn,
            old_name,
            new_parent_frn,
            new_name,
        )
    {
        arena.upsert_by_frn(volume_id, frn, new_parent_frn, new_name, is_dir);
    }
}

pub fn apply_usn_record(arena: &mut FileArena, volume_id: u8, rec: &UsnRecord) {
    if rec.name.is_empty() || rec.name == "." || rec.name == ".." || rec.parent_frn == rec.frn {
        return;
    }
    if (rec.reason & USN_REASON_FILE_DELETE) != 0 {
        if !arena.remove_by_frn(volume_id, rec.frn) && !rec.is_dir() {
            arena.remove_by_parent_frn_and_name(volume_id, rec.parent_frn, &rec.name);
        }
        return;
    }
    if (rec.reason & (USN_REASON_FILE_CREATE | USN_REASON_RENAME_NEW_NAME)) == 0 {
        return;
    }
    let skip_entry = rec.name.starts_with('$')
        || !arena.contains_frn(volume_id, rec.parent_frn)
        || should_skip_walk_entry_with_excludes(&rec.name, rec.attributes, rec.is_dir(), &[]);
    if skip_entry {
        arena.remove_by_frn(volume_id, rec.frn);
        return;
    }
    arena.upsert_by_frn(volume_id, rec.frn, rec.parent_frn, &rec.name, rec.is_dir());
}
