use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};

use crate::core::storage::{Quicklink, Snippet, Storage, expand_quicklink, expand_snippet};
use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext, ResultItem,
    ViewMode,
};
use crate::platform::launch::open_on_monitor;
use crate::platform::paste::read_clipboard_text;
use crate::providers::Provider;

const MAX_RESULTS_PER_PROVIDER: usize = 50;
const MAX_PREVIEW_CHARS: usize = 4096;

const ARG_SEPARATOR: char = '\x1f';

pub(crate) fn encode_quicklink_item_id(id: &str) -> String {
    format!("quicklink:{id}{ARG_SEPARATOR}")
}

pub(crate) fn decode_quicklink_item_id(item_id: &str) -> Option<&str> {
    let payload = item_id.strip_prefix("quicklink:")?;
    let id = payload.split(ARG_SEPARATOR).next()?;
    (!id.is_empty()).then_some(id)
}

pub struct QuicklinksSnippetsProvider {
    storage: Arc<Mutex<Storage>>,
}

impl QuicklinksSnippetsProvider {
    pub fn new(storage: Arc<Mutex<Storage>>) -> Self {
        Self { storage }
    }
}

pub fn export_snippets_json(storage: &Storage) -> Result<String> {
    storage.export_snippets_json()
}

pub fn import_snippets_json(storage: &Storage, json: &str) -> Result<usize> {
    storage.import_snippets_json(json)
}

impl Provider for QuicklinksSnippetsProvider {
    fn id(&self) -> &'static str {
        "quicklinks"
    }

    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(
            mode,
            ViewMode::Root | ViewMode::Quicklinks | ViewMode::Snippets
        )
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if !self.supports_mode(&ctx.mode) || ctx.is_cancelled() {
            return Vec::new();
        }
        let raw = ctx.query.trim();
        let lower = raw.to_lowercase();
        let mut results = Vec::new();

        let include_quicklinks = matches!(ctx.mode, ViewMode::Quicklinks)
            || (matches!(ctx.mode, ViewMode::Root)
                && !ctx.prefs.disabled_providers.contains("quicklinks"));
        let include_snippets = matches!(ctx.mode, ViewMode::Snippets)
            || (matches!(ctx.mode, ViewMode::Root)
                && !ctx.prefs.disabled_providers.contains("snippets"));

        let (quicklinks, snippets) = match self.storage.lock() {
            Ok(guard) => {
                let quicklinks = if include_quicklinks {
                    guard.list_quicklinks().unwrap_or_default()
                } else {
                    Vec::new()
                };
                let snippets = if include_snippets {
                    guard.list_snippets().unwrap_or_default()
                } else {
                    Vec::new()
                };
                (quicklinks, snippets)
            }
            Err(_) => return Vec::new(),
        };

        if include_quicklinks {
            let mut quicklink_results = Vec::new();
            for ql in quicklinks {
                if ctx.is_cancelled() {
                    break;
                }
                if let Some(item) = match_quicklink(&ql, raw, &lower, &ctx.mode, self.id()) {
                    quicklink_results.push(item);
                }
            }
            quicklink_results.sort_by_key(|b| std::cmp::Reverse(b.score));
            quicklink_results.truncate(MAX_RESULTS_PER_PROVIDER);
            results.extend(quicklink_results);
        }

        if include_snippets {
            let mut snippet_results = Vec::new();
            for snip in snippets {
                if ctx.is_cancelled() {
                    break;
                }
                if let Some(item) = match_snippet(&snip, &lower, &ctx.mode, self.id()) {
                    snippet_results.push(item);
                }
            }
            snippet_results.sort_by_key(|b| std::cmp::Reverse(b.score));
            snippet_results.truncate(MAX_RESULTS_PER_PROVIDER);
            results.extend(snippet_results);
        }

        if raw.is_empty() && matches!(ctx.mode, ViewMode::Quicklinks) {
            results.push(ResultItem {
                id: "ql:manage".into(),
                provider_id: self.id(),
                title: "Create or Manage Quicklinks…".into(),
                subtitle: "Add custom web searches and bookmarks in Settings".into(),
                badge: "Action".into(),
                icon: IconSource::Symbol("settings".into()),
                score: 100,
                preview: PreviewContent::None,
                actions: vec![ActionItem::new("open", "Open Library Settings", "Enter")],
                keywords: vec![
                    "create".into(),
                    "new".into(),
                    "add".into(),
                    "quicklink".into(),
                ],
            });
        }
        if raw.is_empty() && matches!(ctx.mode, ViewMode::Snippets) {
            results.push(ResultItem {
                id: "snip:manage".into(),
                provider_id: self.id(),
                title: "Create or Manage Snippets…".into(),
                subtitle: "Add reusable text templates with {date}, {time}, {clipboard}".into(),
                badge: "Action".into(),
                icon: IconSource::Symbol("settings".into()),
                score: 100,
                preview: PreviewContent::None,
                actions: vec![ActionItem::new("open", "Open Library Settings", "Enter")],
                keywords: vec![
                    "create".into(),
                    "new".into(),
                    "add".into(),
                    "snippet".into(),
                ],
            });
        }

        results
    }

    fn execute(&self, item_id: &str, action_id: &str, env: &ExecEnv) -> Result<ExecOutcome> {
        if item_id == "ql:manage" || item_id == "snip:manage" {
            return Ok(ExecOutcome::OpenSettingsTab(4));
        }
        if let Some(ql_id) = decode_quicklink_item_id(item_id) {
            let arg = item_id.split_once(ARG_SEPARATOR).map_or("", |(_, arg)| arg);
            if action_id == "delete" {
                let guard = env
                    .storage
                    .lock()
                    .map_err(|_| anyhow!("storage poisoned"))?;
                guard.delete_quicklink(ql_id)?;
                return Ok(ExecOutcome::RefreshResults);
            }
            let ql = {
                let guard = env
                    .storage
                    .lock()
                    .map_err(|_| anyhow!("storage poisoned"))?;
                guard
                    .list_quicklinks()?
                    .into_iter()
                    .find(|q| q.id == ql_id)
                    .ok_or_else(|| anyhow!("Quicklink not found: {ql_id}"))?
            };
            let target = expand_quicklink(&ql.template, arg);
            return match action_id {
                "" | "open" => {
                    open_on_monitor(&target, env.target_monitor)?;
                    Ok(ExecOutcome::Hide)
                }
                "copy_url" => Ok(ExecOutcome::CopyAndToast {
                    text: target,
                    toast: format!("Copied URL for {}", ql.name),
                }),
                other => Err(anyhow!("Unknown quicklink action: {other}")),
            };
        }

        if let Some(snip_id) = item_id.strip_prefix("snippet:") {
            if action_id == "delete" {
                let guard = env
                    .storage
                    .lock()
                    .map_err(|_| anyhow!("storage poisoned"))?;
                guard.delete_snippet(snip_id)?;
                return Ok(ExecOutcome::RefreshResults);
            }
            let snippet = {
                let guard = env
                    .storage
                    .lock()
                    .map_err(|_| anyhow!("storage poisoned"))?;
                guard
                    .list_snippets()?
                    .into_iter()
                    .find(|s| s.id == snip_id)
                    .ok_or_else(|| anyhow!("Snippet not found: {snip_id}"))?
            };
            let clip = if snippet.body.contains("{clipboard}") {
                env.clipboard_text.clone().or_else(read_clipboard_text)
            } else {
                env.clipboard_text.clone()
            };
            let expanded = expand_snippet(&snippet.body, clip.as_deref());
            return match action_id {
                "" | "paste" => Ok(ExecOutcome::PasteText(expanded)),
                "copy" => Ok(ExecOutcome::CopyAndToast {
                    text: expanded,
                    toast: format!("Copied snippet {}", snippet.name),
                }),
                other => Err(anyhow!("Unknown snippet action: {other}")),
            };
        }

        Err(anyhow!("Invalid quicklinks/snippets item id: {item_id}"))
    }
}

fn match_quicklink(
    ql: &Quicklink,
    raw: &str,
    lower: &str,
    mode: &ViewMode,
    provider_id: &'static str,
) -> Option<ResultItem> {
    let kw = ql.keyword.to_lowercase();
    let name_lower = ql.name.to_lowercase();

    if !raw.is_empty()
        && !kw.is_empty()
        && let Some(rest) = strip_keyword_prefix_unicode_ci(raw, &kw)
    {
        let arg = rest.trim();
        let expanded = expand_quicklink(&ql.template, arg);
        return Some(ResultItem {
            id: encode_quicklink_item_id(&ql.id) + arg,
            provider_id,
            title: format!("{}: {}", ql.name, arg),
            subtitle: expanded.clone(),
            badge: "Quicklink".into(),
            icon: IconSource::Symbol("quicklinks".into()),
            score: 9_000,
            preview: PreviewContent::Text(preview_text(&expanded)),
            actions: vec![
                ActionItem::new("open", "Open Quicklink", "Enter"),
                ActionItem::new("copy_url", "Copy Expanded URL", "Ctrl+C"),
            ],
            keywords: vec![kw, name_lower],
        });
    }

    let score = if lower.is_empty() {
        if matches!(mode, ViewMode::Quicklinks) {
            300
        } else {
            return None;
        }
    } else if kw == lower || name_lower == lower {
        800
    } else if kw.starts_with(lower) || name_lower.starts_with(lower) {
        600
    } else if name_lower.contains(lower) {
        400
    } else {
        return None;
    };

    Some(ResultItem {
        id: encode_quicklink_item_id(&ql.id),
        provider_id,
        title: ql.name.clone(),
        subtitle: format!("{} · {}", ql.keyword, ql.template),
        badge: "Quicklink".into(),
        icon: IconSource::Symbol("quicklinks".into()),
        score,
        preview: PreviewContent::Text(preview_text(&ql.template)),
        actions: vec![
            ActionItem::new("open", "Open Quicklink", "Enter"),
            ActionItem::new("copy_url", "Copy URL", "Ctrl+C"),
            ActionItem::destructive("delete", "Delete Quicklink", "Ctrl+Del"),
        ],
        keywords: vec![kw, name_lower],
    })
}

fn match_snippet(
    snip: &Snippet,
    lower: &str,
    mode: &ViewMode,
    provider_id: &'static str,
) -> Option<ResultItem> {
    let kw = snip.keyword.to_lowercase();
    let name_lower = snip.name.to_lowercase();

    let score = if lower.is_empty() {
        if matches!(mode, ViewMode::Snippets) {
            300
        } else {
            return None;
        }
    } else if !kw.is_empty() && kw == lower {
        8_500
    } else if name_lower.starts_with(lower) || (!kw.is_empty() && kw.starts_with(lower)) {
        650
    } else if name_lower.contains(lower) || snip.body.to_lowercase().contains(lower) {
        450
    } else {
        return None;
    };

    let preview_body = expand_snippet(&snip.body, Some("<clipboard>"));
    Some(ResultItem {
        id: format!("snippet:{}", snip.id),
        provider_id,
        title: snip.name.clone(),
        subtitle: format!("{} · {}", snip.keyword, one_line(&snip.body)),
        badge: "Snippet".into(),
        icon: IconSource::Symbol("snippets".into()),
        score,
        preview: PreviewContent::Text(preview_text(&preview_body)),
        actions: vec![
            ActionItem::new("paste", "Paste Expanded Snippet", "Enter"),
            ActionItem::new("copy", "Copy Expanded Snippet", "Ctrl+C"),
            ActionItem::destructive("delete", "Delete Snippet", "Ctrl+Del"),
        ],
        keywords: vec![kw, name_lower],
    })
}

fn strip_keyword_prefix_unicode_ci<'a>(raw: &'a str, kw_lower: &str) -> Option<&'a str> {
    let mut kw_chars = kw_lower.chars().peekable();
    let mut raw_iter = raw.char_indices();
    while kw_chars.peek().is_some() {
        let (_, ch) = raw_iter.next()?;
        for lc in ch.to_lowercase() {
            if kw_chars.next() != Some(lc) {
                return None;
            }
        }
    }
    let (space_idx, space_ch) = raw_iter.next()?;
    if space_ch != ' ' {
        return None;
    }
    raw.get(space_idx + space_ch.len_utf8()..)
}

fn one_line(s: &str) -> String {
    let joined: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = joined.chars().take(60).collect();
    if joined.chars().count() > 60 {
        out.push('…');
    }
    out
}

fn preview_text(text: &str) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(MAX_PREVIEW_CHARS).collect();
    if chars.next().is_some() && out.pop().is_some() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;

    use super::*;

    fn make_ctx(query: &str, mode: ViewMode) -> QueryContext {
        QueryContext {
            raw_query: query.to_string(),
            query: query.to_string(),
            mode,
            generation: 1,
            cancel_gen: Arc::new(AtomicU64::new(1)),
            prefs: crate::core::types::SearchPrefs::default(),
        }
    }

    #[test]
    fn quicklink_prefix_handles_multibyte_unicode_without_panicking() {
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        storage
            .lock()
            .unwrap()
            .upsert_quicklink(&Quicklink {
                id: "ql:tr".into(),
                keyword: "İ".into(),
                name: "Turkish Search".into(),
                template: "https://example.com/?q={query}".into(),
            })
            .unwrap();
        let provider = QuicklinksSnippetsProvider::new(storage);
        let items = provider.query(&make_ctx("İ hello world", ViewMode::Root));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Turkish Search: hello world");
        assert_eq!(items[0].subtitle, "https://example.com/?q=hello%20world");
    }

    #[test]
    fn quicklinks_and_snippets_disable_independently_in_root() {
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        storage
            .lock()
            .unwrap()
            .upsert_snippet(&Snippet {
                id: "snip:gh".into(),
                keyword: ";gh".into(),
                name: "GitHub Sig".into(),
                body: "https://github.com".into(),
            })
            .unwrap();
        let provider = QuicklinksSnippetsProvider::new(storage);

        // Disable quicklinks only -> snippets still appear
        let mut ctx_no_ql = make_ctx("github", ViewMode::Root);
        ctx_no_ql
            .prefs
            .disabled_providers
            .insert("quicklinks".into());
        let res_no_ql = provider.query(&ctx_no_ql);
        assert!(res_no_ql.iter().all(|r| r.badge == "Snippet"));
        assert!(res_no_ql.iter().any(|r| r.id == "snippet:snip:gh"));

        // Disable snippets only -> quicklinks still appear
        let mut ctx_no_sn = make_ctx("github", ViewMode::Root);
        ctx_no_sn.prefs.disabled_providers.insert("snippets".into());
        let res_no_sn = provider.query(&ctx_no_sn);
        assert!(res_no_sn.iter().all(|r| r.badge == "Quicklink"));
        assert!(res_no_sn.iter().any(|r| r.title == "GitHub Search"));
    }

    #[test]
    fn quicklink_prefix_expands_query() {
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let provider = QuicklinksSnippetsProvider::new(storage);
        let items = provider.query(&make_ctx("gh rust slint", ViewMode::Root));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "GitHub Search: rust slint");
        assert_eq!(
            items[0].subtitle,
            "https://github.com/search?q=rust%20slint"
        );
    }

    #[test]
    fn snippet_tokens_expand_cleanly() {
        let expanded = expand_snippet(
            "Date={date} Time={time} DT={datetime} Clip={clipboard} ID={uuid}",
            Some("hello-world"),
        );
        assert!(!expanded.contains("{date}"));
        assert!(!expanded.contains("{time}"));
        assert!(!expanded.contains("{datetime}"));
        assert!(expanded.contains("Clip=hello-world"));
        assert!(!expanded.contains("{uuid}"));
        assert!(expanded.len() > 50);
    }

    #[test]
    fn snippets_json_export_import_roundtrip() {
        let src = Storage::open_in_memory().unwrap();
        src.upsert_snippet(&Snippet {
            id: "snip:sig".into(),
            keyword: ";sig".into(),
            name: "Email Signature".into(),
            body: "Best,\nAlex ({date})".into(),
        })
        .unwrap();
        let json = export_snippets_json(&src).unwrap();

        let dst = Storage::open_in_memory().unwrap();
        let count = import_snippets_json(&dst, &json).unwrap();
        assert_eq!(count, 1);
        let loaded = dst.list_snippets().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].keyword, ";sig");
        assert_eq!(loaded[0].name, "Email Signature");
    }

    #[test]
    fn canonical_quicklink_id_round_trips_without_query_arguments() {
        let id = "search:日本語";
        let encoded = encode_quicklink_item_id(id);
        assert_eq!(encoded, "quicklink:search:日本語\x1f");
        assert_eq!(decode_quicklink_item_id(&encoded), Some(id));
        assert_eq!(decode_quicklink_item_id(&(encoded + "x\x1fy")), Some(id));
        assert_eq!(decode_quicklink_item_id("quicklink:legacy"), Some("legacy"));
        assert_eq!(decode_quicklink_item_id("snippet:other"), None);
        assert_eq!(decode_quicklink_item_id("quicklink:\x1farg"), None);
    }
}
