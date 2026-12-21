mod events;
mod policy;
mod scan;
#[cfg(test)]
mod tests;
mod watch;

pub(super) use events::apply_watch_events;
pub use events::parse_notify_buffer;
pub use policy::{
    discover_default_roots, should_skip_walk_entry, should_skip_walk_entry_with_excludes,
};
pub use scan::{walk_roots_parallel, walk_roots_parallel_with_excludes};
pub use watch::LiveWatcherGroup;

fn join_child_path(parent: &str, name: &str) -> String {
    if parent.ends_with('\\') {
        format!("{parent}{name}")
    } else {
        format!("{parent}\\{name}")
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
