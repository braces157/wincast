use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::path::Path;
use std::time::{Duration, Instant};

use lru::LruCache;

use super::PNG_THUMB_PREFIX;

const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(60);
const NEGATIVE_CACHE_MAX: usize = 512;

const EXCLUDED_EXTENSION_CACHE: &[&str] = &[
    ".exe",
    ".lnk",
    ".ico",
    ".url",
    ".appref-ms",
    ".msc",
    ".cpl",
    ".png",
    ".jpg",
    ".jpeg",
    ".webp",
    ".bmp",
    ".gif",
];

pub(super) struct ByteBudgetedLru<V> {
    entries: LruCache<String, V>,
    bytes: usize,
    max_bytes: usize,
    cost: fn(&V) -> usize,
}

impl<V> ByteBudgetedLru<V> {
    pub(super) fn new(capacity: usize, max_bytes: usize, cost: fn(&V) -> usize) -> Self {
        Self {
            entries: LruCache::new(NonZeroUsize::new(capacity.max(1)).unwrap()),
            bytes: 0,
            max_bytes,
            cost,
        }
    }

    pub(super) fn get(&mut self, key: &str) -> Option<V>
    where
        V: Clone,
    {
        self.entries.get(key).cloned()
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    pub(super) fn put(&mut self, key: String, value: V) {
        let value_cost = (self.cost)(&value);
        if value_cost > self.max_bytes {
            if let Some(old) = self.entries.pop(&key) {
                self.bytes = self.bytes.saturating_sub((self.cost)(&old));
            }
            return;
        }
        if let Some((_, old)) = self.entries.push(key, value) {
            self.bytes = self.bytes.saturating_sub((self.cost)(&old));
        }
        self.bytes = self.bytes.saturating_add(value_cost);
        while self.bytes > self.max_bytes {
            let Some((_, evicted)) = self.entries.pop_lru() else {
                self.bytes = 0;
                break;
            };
            self.bytes = self.bytes.saturating_sub((self.cost)(&evicted));
        }
    }
}

pub(super) struct NegativeCache {
    entries: HashMap<String, Instant>,
}

impl NegativeCache {
    pub(super) fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    pub(super) fn contains(&mut self, key: &str) -> bool {
        let Some(&recorded) = self.entries.get(key) else {
            return false;
        };
        if recorded.elapsed() < NEGATIVE_CACHE_TTL {
            true
        } else {
            self.entries.remove(key);
            false
        }
    }

    pub(super) fn record(&mut self, key: String) {
        let now = Instant::now();
        self.entries
            .retain(|_, recorded| now.duration_since(*recorded) < NEGATIVE_CACHE_TTL);
        if self.entries.len() >= NEGATIVE_CACHE_MAX
            && !self.entries.contains_key(&key)
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, recorded)| **recorded)
                .map(|(key, _)| key.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, now);
    }
}

fn starts_with_ignore_ascii_case(value: &str, prefix: &str) -> bool {
    value
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn is_local_fs_path(path: &str) -> bool {
    if path.starts_with("\\\\") || path.starts_with("//") {
        return false;
    }
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || path.starts_with('\\')
        || path.starts_with('/')
}

pub(super) fn normalize_icon_cache_key(key: &str) -> String {
    extension_cache_key(key).unwrap_or_else(|| key.to_string())
}

pub(super) fn extension_cache_key(key: &str) -> Option<String> {
    if key.starts_with(PNG_THUMB_PREFIX) || starts_with_ignore_ascii_case(key, "shell:") {
        return None;
    }
    let path = Path::new(key);
    if !path.is_absolute() && !key.contains('\\') && !key.contains('/') {
        return None;
    }
    let extension = path.extension()?.to_str()?;
    if extension.is_empty() {
        return None;
    }
    let ext_lower = format!(".{}", extension.to_ascii_lowercase());
    if EXCLUDED_EXTENSION_CACHE.contains(&ext_lower.as_str()) {
        return None;
    }
    if is_local_fs_path(key) && !path.is_file() {
        return None;
    }
    Some(format!("ext:{ext_lower}"))
}

#[cfg(test)]
mod tests {
    use super::super::RgbaIcon;
    use super::*;
    use std::sync::Arc;

    #[test]
    fn lru_capacity_accounting() {
        let mut cache = ByteBudgetedLru::new(2, 100, Vec::<u8>::len);
        for key in ["a", "b", "c"] {
            cache.put(key.into(), vec![0; 10]);
        }
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.bytes, 20);
        assert!(cache.get("a").is_none());
        cache.put("b".into(), vec![0; 90]);
        assert_eq!(cache.bytes, 100);
        assert!(cache.get("c").is_some());
    }

    #[test]
    fn byte_budgeted_lru_evicts_least_recently_used_entries() {
        let mut cache: ByteBudgetedLru<Arc<RgbaIcon>> =
            ByteBudgetedLru::new(16, 100, |icon: &Arc<RgbaIcon>| icon.rgba.len());
        let make = |seed: u8| {
            Arc::new(RgbaIcon {
                width: 2,
                height: 2,
                rgba: vec![seed; 16],
            })
        };
        for (idx, key) in ["a", "b", "c", "d", "e", "f"].into_iter().enumerate() {
            cache.put(key.to_string(), make(idx as u8));
        }
        assert!(cache.get("a").is_some());
        cache.put("g".to_string(), make(7));
        assert!(cache.get("b").is_none());
        assert!(cache.get("a").is_some());
    }
}
