use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};

use super::row::one_line;
use super::{
    Ask, BROWSE_MODE, EPHEMERAL_PREFIX, Group, MAX_VIEW_ROWS, PLUGINS, PROVIDER_ID, Plugin, Row,
    RowsFn, Run, STABLE_PREFIX, SharedStorage, by_stable_id, index_of,
};
use crate::core::storage::Storage;
use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext, ResultItem,
    ViewMode,
};
use crate::platform::launch::open_on_monitor;
use crate::providers::Provider;

/// `trigger text` is an explicit request, so its answer goes above everything but math.
const ASKED_SCORE: i64 = 100_000;
/// A bare trigger word can also be the start of an app name, which should win on an exact match.
const BARE_SCORE: i64 = 24_000;
/// Recognized without a trigger word, such as `5pm london in tokyo`.
const RECOGNIZED_SCORE: i64 = 60_000;
/// The user gave this word to a quicklink or snippet of their own, which should come first.
const TAKEN_SCORE: i64 = 5_000;
/// Plugin names match like app names but rank below them.
const LAUNCHER_SCORE: i64 = -12_000;
const MIN_NAME_MATCH: usize = 2;

pub struct PluginsProvider {
    storage: SharedStorage,
}

impl PluginsProvider {
    pub fn new(storage: Arc<Mutex<Storage>>) -> Self {
        Self { storage }
    }

    fn ask<'a>(&'a self, text: &'a str, trigger: &'a str, ctx: &'a QueryContext) -> Ask<'a> {
        Ask {
            text,
            trigger,
            storage: &self.storage,
            ctx,
        }
    }

    /// Whether a quicklink or snippet uses `word`. Only read once a plugin's word is typed.
    fn is_taken(&self, word: &str) -> bool {
        let storage = super::lock(&self.storage);
        let is_word = |keyword: &str| keyword.trim().eq_ignore_ascii_case(word);
        storage
            .list_quicklinks()
            .is_ok_and(|links| links.iter().any(|link| is_word(&link.keyword)))
            || storage
                .list_snippets()
                .is_ok_and(|snippets| snippets.iter().any(|snippet| is_word(&snippet.keyword)))
    }

    fn main_search(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        let on = ctx.prefs.plugins;
        let query = ctx.query.trim();
        let mut out = Vec::new();
        if query.is_empty() {
            for id in &ctx.prefs.favorites {
                if let Some((index, entry)) = by_stable_id(id)
                    && on.contains(index)
                {
                    let plugin = &PLUGINS[index];
                    match entry {
                        None => out.push(launcher_item(plugin, true, 0)),
                        Some(key) => {
                            if let Some(row) = plugin.entry_row(key) {
                                out.push(row.into_item(plugin, 0));
                            }
                        }
                    }
                }
            }
            return out;
        }

        let (head, rest) = split_head(query);
        let asked = !rest.is_empty() || ctx.raw_query.ends_with(char::is_whitespace);
        let trigger = head.to_ascii_lowercase();
        for (index, plugin) in PLUGINS.iter().enumerate() {
            if !on.contains(index) {
                continue;
            }
            if ctx.is_cancelled() {
                return Vec::new();
            }
            if plugin.triggers.contains(&trigger.as_str()) {
                let base = if self.is_taken(&trigger) {
                    TAKEN_SCORE
                } else if asked {
                    ASKED_SCORE
                } else {
                    BARE_SCORE
                };
                let ask = self.ask(rest, &trigger, ctx);
                if !collect(plugin, plugin.rows, &ask, base, &mut out) {
                    out.push(usage_row(plugin).into_item(plugin, base));
                }
                continue;
            }
            if let Some(root) = plugin.root {
                let ask = self.ask(query, "", ctx);
                collect(plugin, root, &ask, RECOGNIZED_SCORE, &mut out);
            }
            let alias_hit = ctx.prefs.aliases.iter().any(|(id, alias)| {
                by_stable_id(id) == Some((index, None)) && starts_with_ci(alias, query)
            });
            if alias_hit || (query.len() >= MIN_NAME_MATCH && name_matches(plugin, query)) {
                out.push(launcher_item(plugin, true, LAUNCHER_SCORE));
            }
        }
        out
    }

    fn own_view(&self, ctx: &QueryContext, mode_id: &str) -> Vec<ResultItem> {
        let Some((index, _)) = by_stable_id(mode_id) else {
            return Vec::new();
        };
        let plugin = &PLUGINS[index];
        if !ctx.prefs.plugins.contains(index) {
            return vec![launcher_item(plugin, false, 0)];
        }
        let mut out = Vec::new();
        let ask = self.ask(ctx.query.trim(), "", ctx);
        if !collect(plugin, plugin.rows, &ask, ASKED_SCORE, &mut out) {
            out.push(usage_row(plugin).into_item(plugin, ASKED_SCORE));
        }
        out
    }
}

/// Adds a plugin's answers to `out`, best first. False when it had none.
fn collect(
    plugin: &'static Plugin,
    answer: RowsFn,
    ask: &Ask,
    base: i64,
    out: &mut Vec<ResultItem>,
) -> bool {
    let mut rows = Vec::new();
    answer(ask, &mut rows);
    let found = !rows.is_empty();
    out.extend(
        rows.into_iter()
            .take(MAX_VIEW_ROWS)
            .enumerate()
            .map(|(index, row)| row.into_item(plugin, base - index as i64)),
    );
    found
}

impl Provider for PluginsProvider {
    fn id(&self) -> &'static str {
        PROVIDER_ID
    }

    fn supports_mode(&self, mode: &ViewMode) -> bool {
        match mode {
            ViewMode::Root => true,
            ViewMode::Extension { id, .. } => id == BROWSE_MODE || id.starts_with(STABLE_PREFIX),
            _ => false,
        }
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        match &ctx.mode {
            ViewMode::Root => self.main_search(ctx),
            ViewMode::Extension { id, .. } if id == BROWSE_MODE => browse(ctx),
            ViewMode::Extension { id, .. } => self.own_view(ctx, id),
            _ => Vec::new(),
        }
    }

    fn execute(&self, item_id: &str, action_id: &str, env: &ExecEnv) -> Result<ExecOutcome> {
        if action_id == "plugin_settings" {
            return Ok(ExecOutcome::OpenSettingsTab(super::SETTINGS_TAB));
        }
        let mut action_id = action_id;
        let (plugin, payload) = if let Some((index, entry)) = by_stable_id(item_id) {
            let plugin = &PLUGINS[index];
            let Some(key) = entry else {
                return Ok(ExecOutcome::SwitchMode(plugin.mode()));
            };
            let row = plugin
                .entry_row(key)
                .ok_or_else(|| anyhow!("{} no longer has that entry", plugin.name))?;
            // Pins and hotkeys run an entry without naming an action.
            if action_id.is_empty() {
                action_id = row.primary_action();
            }
            (plugin, row.into_payload())
        } else {
            let (id, payload) = item_id
                .strip_prefix(EPHEMERAL_PREFIX)
                .and_then(|rest| rest.split_once(':'))
                .ok_or_else(|| anyhow!("Unknown plugin item"))?;
            let index = index_of(id).ok_or_else(|| anyhow!("Unknown plugin: {id}"))?;
            (&PLUGINS[index], payload.to_owned())
        };
        match action_id {
            "copy" => Ok(ExecOutcome::CopyAndToast {
                toast: format!("Copied {}", short(&payload)),
                text: payload,
            }),
            "copy_secret" => Ok(ExecOutcome::CopyAndToast {
                toast: "Copied".into(),
                text: payload,
            }),
            "paste" => Ok(ExecOutcome::PasteText(payload)),
            "open" => {
                open_on_monitor(&payload, env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "fill" => Ok(ExecOutcome::SwitchModeWithQuery(ViewMode::Root, payload)),
            action => {
                let run = plugin
                    .run
                    .ok_or_else(|| anyhow!("{} has no action {action}", plugin.name))?;
                run(&Run {
                    action,
                    payload: &payload,
                    env,
                })
            }
        }
    }
}

impl Plugin {
    /// Rebuilds a fixed entry from its key, for pins, hotkeys and execution.
    fn entry_row(&self, key: &str) -> Option<Row> {
        (self.entry?)(key)
    }
}

/// Title and icon of a pinned, aliased or hotkeyed plugin id.
pub fn describe(item_id: &str) -> Option<(String, IconSource)> {
    let (index, entry) = by_stable_id(item_id)?;
    let plugin = &PLUGINS[index];
    let item = match entry {
        None => launcher_item(plugin, true, 0),
        Some(key) => plugin.entry_row(key)?.into_item(plugin, 0),
    };
    Some((item.title, item.icon))
}

fn split_head(query: &str) -> (&str, &str) {
    query
        .split_once(char::is_whitespace)
        .map_or((query, ""), |(head, rest)| (head, rest.trim_start()))
}

pub(super) fn starts_with_ci(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Whether every word of `query` starts some word of `text` or `more`.
pub(super) fn words_match(query: &str, text: &str, more: &str) -> bool {
    query.split_whitespace().all(|wanted| {
        text.split(|c: char| !c.is_alphanumeric())
            .chain(more.split_whitespace())
            .any(|word| starts_with_ci(word, wanted))
    })
}

fn name_matches(plugin: &Plugin, query: &str) -> bool {
    words_match(query, plugin.name, "")
        || plugin
            .triggers
            .iter()
            .any(|trigger| starts_with_ci(trigger, query))
}

fn launcher_item(plugin: &'static Plugin, on: bool, score: i64) -> ResultItem {
    let open = ActionItem::new("run", format!("Open {}", plugin.name), "Enter");
    let toggle = |shortcut: &str| {
        let verb = if on { "Turn Off" } else { "Turn On" };
        ActionItem::new(
            "toggle_plugin",
            format!("{verb} {}", plugin.name),
            shortcut.to_owned(),
        )
    };
    let actions = if on {
        vec![
            open,
            toggle("Ctrl+Shift+T"),
            ActionItem::new("plugin_settings", "Plugin Settings", ""),
        ]
    } else {
        vec![
            toggle("Enter"),
            ActionItem::new("plugin_settings", "Plugin Settings", ""),
        ]
    };
    ResultItem {
        id: plugin.stable_id(),
        provider_id: PROVIDER_ID,
        title: plugin.name.to_owned(),
        subtitle: if on {
            plugin.about.to_owned()
        } else {
            format!("Turned off · {}", plugin.about)
        },
        badge: plugin.group.label().to_owned(),
        icon: IconSource::Symbol(plugin.icon.to_owned()),
        score,
        preview: PreviewContent::Rich {
            title: String::new(),
            text: plugin.about.to_owned(),
            is_code: false,
            image_path: None,
            meta: vec![
                crate::core::types::PreviewMetaRow::new("Type", plugin.triggers.join(", ")),
                crate::core::types::PreviewMetaRow::new("Example", plugin.example),
                crate::core::types::PreviewMetaRow::new("Status", if on { "On" } else { "Off" }),
            ],
        },
        actions,
        keywords: vec![format!(
            "{} {} {}",
            plugin.triggers.join(" "),
            plugin.name,
            plugin.about
        )],
    }
}

fn usage_row(plugin: &'static Plugin) -> Row {
    Row::hint(
        plugin.about,
        format!("Try: {}", plugin.example),
        plugin.example,
    )
}

fn browse(ctx: &QueryContext) -> Vec<ResultItem> {
    let query = ctx.query.trim();
    let mut out = Vec::with_capacity(PLUGINS.len());
    for group in Group::ALL {
        for (index, plugin) in PLUGINS.iter().enumerate() {
            if plugin.group != group {
                continue;
            }
            let on = ctx.prefs.plugins.contains(index);
            if query.is_empty()
                || name_matches(plugin, query)
                || words_match(query, plugin.about, group.label())
            {
                let mut item = launcher_item(plugin, on, 1_000 - out.len() as i64);
                // The heading already names the group, so the row shows the word to type.
                plugin.triggers[0].clone_into(&mut item.badge);
                out.push(item);
            }
        }
    }
    out
}

fn short(value: &str) -> String {
    const MAX: usize = 48;
    let line = one_line(value);
    match line.char_indices().nth(MAX) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line,
    }
}
