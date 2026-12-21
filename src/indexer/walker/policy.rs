use super::to_wide_null;
use directories::UserDirs;
use std::collections::HashSet;
use std::path::PathBuf;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM, GetDriveTypeW,
    GetLogicalDrives,
};
use windows::core::PCWSTR;

const DRIVE_FIXED: u32 = 3;
const SKIP_DIR_NAMES: &[&str] = &[
    "$recycle.bin",
    "$windows.~bt",
    "$windows.~ws",
    "system volume information",
    "windows",
    "windowsapps",
    "programdata",
    "package cache",
    "recovery",
    "perflogs",
    "msocache",
    "node_modules",
    ".git",
    ".hg",
    ".svn",
    ".venv",
    "__pycache__",
    "__macosx",
    "target",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".cache",
    ".cargo",
    ".rustup",
    ".nuget",
    ".gradle",
    ".m2",
    ".npm",
    ".pnpm-store",
    ".yarn",
    "appdata",
    "winsxs",
    "installer",
    "gpucache",
    "code cache",
    "dxcache",
    "shadercache",
    "glcache",
    "site-packages",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    "crashpad",
    "cachestorage",
    "service worker",
    "dawncache",
    "dawngraphitecache",
    "grshadercache",
    "graphitedawncache",
    "indexeddb",
    "webstorage",
    "blob storage",
    "local storage",
    "session storage",
    ".pnpm",
    ".turbo",
    ".parcel-cache",
    ".webpack",
    ".vite",
    ".angular",
    ".svelte-kit",
    "onedrivetemp",
];

pub fn discover_default_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();

    if let Some(user_dirs) = UserDirs::new() {
        let home = user_dirs.home_dir().to_path_buf();
        if home.exists() {
            seen.insert(home.to_string_lossy().to_lowercase());
            roots.push(home);
        }
    }

    let system_drive = std::env::var("SystemDrive")
        .ok()
        .and_then(|s| s.bytes().next())
        .map(|b| b.to_ascii_uppercase())
        .unwrap_or(b'C');

    let mask = unsafe { GetLogicalDrives() };
    for bit in 0..26u8 {
        if (mask & (1u32 << bit)) == 0 {
            continue;
        }
        let letter = b'A' + bit;
        if letter == system_drive {
            continue;
        }
        let root_str = format!("{}:\\", letter as char);
        let wide = to_wide_null(&root_str);
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 string.
        let drive_type = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
        if drive_type == DRIVE_FIXED {
            let key = root_str.to_lowercase();
            if seen.insert(key) {
                roots.push(PathBuf::from(root_str));
            }
        }
    }

    if roots.is_empty() {
        roots.push(PathBuf::from(format!("{}:\\", system_drive as char)));
    }
    roots
}

pub fn should_skip_walk_entry(name: &str, attrs: u32, is_dir: bool) -> bool {
    should_skip_walk_entry_with_excludes(name, attrs, is_dir, &[])
}

pub fn should_skip_walk_entry_with_excludes(
    name: &str,
    attrs: u32,
    is_dir: bool,
    extra_excludes: &[String],
) -> bool {
    if name == "." || name == ".." || name.is_empty() {
        return true;
    }
    if (attrs & FILE_ATTRIBUTE_SYSTEM.0) != 0 {
        return true;
    }
    if is_dir && (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return true;
    }
    if is_dir {
        let lower = name.to_lowercase();
        if SKIP_DIR_NAMES.contains(&lower.as_str()) || extra_excludes.iter().any(|ex| ex == &lower)
        {
            return true;
        }
        if lower.starts_with('.') && (attrs & FILE_ATTRIBUTE_HIDDEN.0) != 0 {
            return true;
        }
    }
    false
}

pub(super) fn relative_path_has_skipped_dir(rel_path: &str, extra_excludes: &[String]) -> bool {
    let trailing_separator = rel_path.ends_with('\\');
    let mut segments = rel_path
        .split('\\')
        .filter(|seg| !seg.is_empty())
        .peekable();
    while let Some(seg) = segments.next() {
        if segments.peek().is_none() && !trailing_separator {
            break;
        }
        if SKIP_DIR_NAMES
            .iter()
            .any(|skip| seg.eq_ignore_ascii_case(skip))
            || extra_excludes.iter().any(|ex| seg.eq_ignore_ascii_case(ex))
            || seg.starts_with('.')
        {
            return true;
        }
    }
    false
}
