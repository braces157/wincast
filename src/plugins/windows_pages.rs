//! Windows settings pages, control panels and admin tools as searchable entries.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::LazyLock;

use super::provider::words_match;
use super::{Ask, Row};

/// Key, title, target and extra words. The key is stored by pins and hotkeys, so keep it.
const PAGES: &str = include_str!("data/pages.tsv");

struct Page {
    key: &'static str,
    title: &'static str,
    target: &'static str,
    more: &'static str,
}

fn pages() -> impl Iterator<Item = Page> {
    PAGES.lines().filter_map(|line| {
        let mut parts = line.split('\t');
        Some(Page {
            key: parts.next()?,
            title: parts.next()?,
            target: parts.next()?,
            more: parts.next().unwrap_or_default(),
        })
    })
}

// Probe once, on the first matching tool, rather than hitting disk on every keystroke.
static TOOLS: LazyLock<HashMap<&'static str, String>> = LazyLock::new(|| {
    let windows =
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()));
    let dirs = [windows.join("System32"), windows];
    pages()
        .filter(|page| !page.target.contains(':'))
        .filter_map(|page| {
            let path = dirs
                .iter()
                .map(|dir| dir.join(page.target))
                .find(|path| path.is_file())?;
            Some((page.target, path.to_str()?.to_owned()))
        })
        .collect()
});

fn target(page: &Page) -> Option<&'static str> {
    if page.target.contains(':') {
        Some(page.target)
    } else {
        TOOLS.get(page.target).map(String::as_str)
    }
}

fn row(page: &Page) -> Option<Row> {
    let kind = if page.target.starts_with("ms-settings:") {
        "Windows Settings"
    } else if page.target.contains(':') {
        "Windows"
    } else {
        "Windows tool"
    };
    let icon = if page.target.starts_with("ms-settings:") {
        "windows_settings"
    } else {
        "tools"
    };
    Some(
        Row::open(page.title, kind, target(page)?)
            .icon(icon)
            .badge("Windows")
            .entry(page.key, page.more),
    )
}

pub(super) fn entry(key: &str) -> Option<Row> {
    row(&pages().find(|page| page.key == key)?)
}

pub(super) fn rows(ask: &Ask, out: &mut Vec<Row>) {
    out.extend(
        pages()
            .filter(|page| words_match(ask.text, page.title, page.more))
            .filter_map(|page| {
                let kind = if page.target.starts_with("ms-settings:") {
                    "Windows Settings"
                } else {
                    "Windows tool"
                };
                Some(Row::open(page.title, kind, target(&page)?))
            }),
    );
}

/// Offers pages in the main search once enough letters are typed to be meant.
pub(super) fn root(ask: &Ask, out: &mut Vec<Row>) {
    const MIN_LETTERS: usize = 3;
    const MAX_ROWS: usize = 8;
    if ask.text.len() < MIN_LETTERS {
        return;
    }
    out.extend(
        pages()
            .filter(|page| words_match(ask.text, page.title, page.more))
            .filter_map(|page| row(&page))
            .take(MAX_ROWS),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_have_unique_keys_and_safe_targets() {
        let all: Vec<_> = pages().collect();
        assert_eq!(all.len(), PAGES.lines().count());
        assert!(all.len() > 90);
        let keys: std::collections::HashSet<_> = all.iter().map(|page| page.key).collect();
        assert_eq!(keys.len(), all.len());
        for page in &all {
            assert_eq!(entry(page.key).is_some(), target(page).is_some());
            assert!(!page.key.contains(['/', ':', ' ']), "{}", page.key);
            let tool = page.target.rsplit_once('.').is_some_and(|(name, kind)| {
                matches!(kind, "exe" | "msc" | "cpl") && !name.contains(['\\', '/', ' '])
            });
            assert!(tool || page.target.contains(':'), "{}", page.target);
        }
    }

    #[test]
    fn missing_tools_are_hidden_and_settings_uris_still_work() {
        let mut page = pages().find(|page| page.key == "restore").unwrap();
        page.target = "wincast-missing-tool.exe";
        assert!(row(&page).is_none());
        let display = entry("display").unwrap();
        assert_eq!(display.into_payload(), "ms-settings:display");
    }

    #[test]
    fn required_tools_exist_on_this_pc() {
        let missing: Vec<_> = pages()
            .filter(|page| target(page).is_none())
            .map(|page| page.target)
            .collect();
        // Home can omit policy editors. The Windows CI image lacks System Restore.
        let optional = ["gpedit.msc", "secpol.msc", "rstrui.exe"];
        assert!(
            missing.iter().all(|target| optional.contains(target)),
            "{missing:?}"
        );
    }
}
