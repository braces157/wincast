//! Optional native tools.
//!
//! Every plugin is one entry in a static table. Turning a plugin off clears one bit in the
//! [`PluginSet`] carried by each query, and a plugin that is on does no work until its trigger
//! word is typed, so neither state costs memory, threads or disk while Wincast sits idle.

mod calc;
mod convert;
mod datetime;
mod dev;
mod dev_reference;
mod encode;
mod hash;
mod json;
mod lists;
mod network;
mod pickers;
mod places;
mod power;
mod provider;
mod qr;
mod random;
mod registry;
mod row;
mod screen;
mod system;
#[cfg(test)]
mod tests;
mod text;
mod timers;
mod web;
mod windows_pages;
mod zones;

use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Result;

use crate::core::settings::AppSettings;
use crate::core::storage::Storage;
use crate::core::types::{ExecEnv, ExecOutcome, PluginSet, QueryContext, ViewMode};
use crate::platform::paste::read_clipboard_text;

pub use provider::{PluginsProvider, describe};
pub use registry::PLUGINS;
pub(crate) use row::Row;

pub const PROVIDER_ID: &str = "plugins";
/// Settings tab that lists every plugin with its switch.
pub const SETTINGS_TAB: i32 = 8;
/// Ids with this prefix carry generated or typed text and must never be persisted.
pub const EPHEMERAL_PREFIX: &str = "plug:";
/// Ids with this prefix name a plugin or one of its fixed entries, so they can be pinned,
/// aliased, bound to a hotkey and ranked by use.
pub const STABLE_PREFIX: &str = "plugin:";
/// Rows shown in the plugin list and in a plugin's own view.
pub const MAX_VIEW_ROWS: usize = PluginSet::CAPACITY;
const BROWSE_MODE: &str = "plugins";
/// Largest text a plugin accepts from the clipboard.
const MAX_INPUT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Everyday,
    Text,
    Developer,
    System,
    Web,
}

impl Group {
    pub const ALL: [Self; 5] = [
        Self::Everyday,
        Self::Text,
        Self::Developer,
        Self::System,
        Self::Web,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Everyday => "Everyday",
            Self::Text => "Text",
            Self::Developer => "Developer",
            Self::System => "System",
            Self::Web => "Web & Network",
        }
    }
}

/// What the user asked a plugin.
pub(crate) struct Ask<'a> {
    /// The text after the trigger word, or the whole query inside the plugin's own view.
    pub text: &'a str,
    /// The trigger word in lowercase, or "" when the plugin was opened from a row.
    pub trigger: &'a str,
    pub storage: &'a Mutex<Storage>,
    pub ctx: &'a QueryContext,
}

impl Ask<'_> {
    /// The typed argument, or the clipboard text when nothing was typed.
    pub fn text_or_clipboard(&self) -> Option<String> {
        if !self.text.is_empty() {
            return Some(self.text.to_owned());
        }
        read_clipboard_text()
            .filter(|clip| !clip.trim().is_empty() && clip.len() <= MAX_INPUT_BYTES)
    }

    pub fn uses_clipboard(&self) -> bool {
        self.text.is_empty()
    }
}

/// An action chosen on one of a plugin's rows.
pub(crate) struct Run<'a> {
    pub action: &'a str,
    pub payload: &'a str,
    pub env: &'a ExecEnv,
}

type RowsFn = fn(&Ask, &mut Vec<Row>);
type EntryFn = fn(&str) -> Option<Row>;
type RunFn = fn(&Run) -> Result<ExecOutcome>;

pub struct Plugin {
    pub id: &'static str,
    pub name: &'static str,
    pub about: &'static str,
    pub group: Group,
    pub icon: &'static str,
    /// Words that call the plugin from the main search box. The first one is shown to the user.
    pub triggers: &'static [&'static str],
    pub example: &'static str,
    rows: RowsFn,
    /// Answers main-search queries that carry no trigger word. Must reject other text cheaply.
    root: Option<RowsFn>,
    /// Rebuilds one fixed entry from its key.
    entry: Option<EntryFn>,
    run: Option<RunFn>,
    /// Actions that touch the network or can block, so they run off the UI thread.
    slow_actions: &'static [&'static str],
}

impl Plugin {
    #[allow(clippy::too_many_arguments)]
    const fn new(
        id: &'static str,
        name: &'static str,
        about: &'static str,
        group: Group,
        icon: &'static str,
        triggers: &'static [&'static str],
        example: &'static str,
        rows: RowsFn,
    ) -> Self {
        Self {
            id,
            name,
            about,
            group,
            icon,
            triggers,
            example,
            rows,
            root: None,
            entry: None,
            run: None,
            slow_actions: &[],
        }
    }

    const fn root(mut self, root: RowsFn) -> Self {
        self.root = Some(root);
        self
    }

    const fn entry(mut self, entry: EntryFn) -> Self {
        self.entry = Some(entry);
        self
    }

    const fn run(mut self, run: RunFn) -> Self {
        self.run = Some(run);
        self
    }

    const fn slow(mut self, actions: &'static [&'static str]) -> Self {
        self.slow_actions = actions;
        self
    }

    pub fn stable_id(&self) -> String {
        format!("{STABLE_PREFIX}{}", self.id)
    }

    pub fn mode(&self) -> ViewMode {
        ViewMode::Extension {
            id: self.stable_id(),
            title: self.name.to_owned(),
        }
    }
}

pub fn browse_mode() -> ViewMode {
    ViewMode::Extension {
        id: BROWSE_MODE.to_owned(),
        title: "Plugins".to_owned(),
    }
}

pub fn index_of(id: &str) -> Option<usize> {
    PLUGINS.iter().position(|plugin| plugin.id == id)
}

/// Finds the plugin named by a stable id: `plugin:<id>` or `plugin:<id>/<entry>`.
pub fn by_stable_id(item_id: &str) -> Option<(usize, Option<&str>)> {
    let rest = item_id.strip_prefix(STABLE_PREFIX)?;
    let (id, entry) = rest
        .split_once('/')
        .map_or((rest, None), |(id, entry)| (id, Some(entry)));
    Some((index_of(id)?, entry))
}

pub fn is_on(settings: &AppSettings, plugin: &Plugin) -> bool {
    settings.plugins.get(plugin.id).copied().unwrap_or(true)
}

pub fn enabled_set(settings: &AppSettings) -> PluginSet {
    let mut set = PluginSet::default();
    if settings.plugins_enabled {
        for (index, plugin) in PLUGINS.iter().enumerate() {
            if is_on(settings, plugin) {
                set.insert(index);
            }
        }
    }
    set
}

pub fn item_index(item_id: &str) -> Option<usize> {
    if let Some((index, _)) = by_stable_id(item_id) {
        return Some(index);
    }
    let (id, _) = item_id.strip_prefix(EPHEMERAL_PREFIX)?.split_once(':')?;
    index_of(id)
}

/// The plugin that produced a row, for toggling it from the action panel.
pub fn plugin_for_item(item_id: &str) -> Option<&'static Plugin> {
    PLUGINS.get(item_index(item_id)?)
}

pub fn is_slow_action(item_id: &str, action_id: &str) -> bool {
    plugin_for_item(item_id).is_some_and(|plugin| plugin.slow_actions.contains(&action_id))
}

/// Icon next to the title while a plugin's own view is open.
pub fn mode_icon(mode: &ViewMode) -> &'static str {
    match mode {
        ViewMode::Extension { id, .. } => {
            by_stable_id(id).map_or("plugin", |(index, _)| PLUGINS[index].icon)
        }
        _ => "",
    }
}

/// Heading of a row in the plugin list, where rows are grouped by topic.
pub fn list_heading(item_id: &str) -> &'static str {
    match by_stable_id(item_id) {
        Some((index, None)) => PLUGINS[index].group.label(),
        _ => "",
    }
}

/// Search box hint while a plugin's own view is open.
pub fn placeholder(mode_id: &str) -> &'static str {
    match by_stable_id(mode_id) {
        Some((index, _)) => PLUGINS[index].about,
        None => "Search plugins by name or what they do...",
    }
}

/// Drops everything plugins cached for the open launcher.
pub fn release_caches() {
    web::release_cache();
    places::release_cache();
}

type SharedStorage = Arc<Mutex<Storage>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}
