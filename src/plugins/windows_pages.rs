//! Windows settings pages, control panels and admin tools as searchable entries.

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

fn row(page: &Page) -> Row {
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
    Row::open(page.title, kind, page.target)
        .icon(icon)
        .badge("Windows")
        .entry(page.key, page.more)
}

pub(super) fn entry(key: &str) -> Option<Row> {
    pages().find(|page| page.key == key).map(|page| row(&page))
}

pub(super) fn rows(ask: &Ask, out: &mut Vec<Row>) {
    out.extend(
        pages()
            .filter(|page| words_match(ask.text, page.title, page.more))
            .map(|page| {
                let kind = if page.target.starts_with("ms-settings:") {
                    "Windows Settings"
                } else {
                    "Windows tool"
                };
                Row::open(page.title, kind, page.target)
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
            .take(MAX_ROWS)
            .map(|page| row(&page)),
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
            assert!(entry(page.key).is_some());
            assert!(!page.key.contains(['/', ':', ' ']), "{}", page.key);
            let tool = page.target.rsplit_once('.').is_some_and(|(name, kind)| {
                matches!(kind, "exe" | "msc" | "cpl") && !name.contains(['\\', '/', ' '])
            });
            assert!(tool || page.target.contains(':'), "{}", page.target);
        }
    }

    #[test]
    fn tools_exist_on_this_pc() {
        let system =
            std::path::Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32");
        let missing: Vec<_> = pages()
            .filter(|page| !page.target.contains(':'))
            .filter(|page| {
                !system.join(page.target).exists() && !system.join("..").join(page.target).exists()
            })
            .map(|page| page.target)
            .collect();
        // Group Policy and Local Security Policy are left out of the Home edition.
        let pro_only = [
            "gpedit.msc",
            "secpol.msc",
            "lusrmgr.msc",
            "printmanagement.msc",
        ];
        assert!(
            missing.iter().all(|target| pro_only.contains(target)),
            "{missing:?}"
        );
    }
}
