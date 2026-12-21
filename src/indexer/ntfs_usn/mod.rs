mod apply;
mod journal;
mod record;
mod scan;
#[cfg(test)]
mod tests;
mod volume;

pub use apply::apply_usn_record;
pub use journal::spawn_usn_journal_watchers;
pub(super) use journal::watch_with_rebuild_callback;
pub use record::{UsnRecord, for_each_usn_record_v2, parse_usn_records_v2};
pub use scan::scan_all_ntfs_volumes;
pub use volume::discover_ntfs_volumes;

const IOCTL_BUF_SIZE: usize = 64 * 1024;
