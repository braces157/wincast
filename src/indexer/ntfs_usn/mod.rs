mod changes;
mod file_table;
mod journal;
mod record;
mod scan;
#[cfg(test)]
pub(in crate::indexer) mod tests;
mod volume;

pub(super) use journal::{Follower, JournalLost, backlog, skip_lost};
pub(super) use scan::{ScanPace, scan_disks, unix_seconds};
pub use volume::discover_ntfs_volumes;
pub(super) use volume::{Disks, LocalDisks};

const IOCTL_BUF_SIZE: usize = 64 * 1024;
