use crate::app_state::SharedRuntime;
use crate::core::types::{Quicklink, Snippet};
use crate::{
    AppWindow, UiAliasItem, UiFavoriteItem, UiGlobalHotkeyItem, UiQuicklinkItem, UiSnippetItem,
};
use slint::{ModelRc, SharedString, VecModel};
use std::collections::HashMap;
use std::sync::Arc;

pub fn resolve_item_title_and_kind(rt: &Arc<SharedRuntime>, id: &str) -> (String, String) {
    let (links, snippets) = {
        let db = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
        (
            db.list_quicklinks().unwrap_or_default(),
            db.list_snippets().unwrap_or_default(),
        )
    };
    LibraryNames::new(&links, &snippets).resolve(rt, id)
}

struct LibraryNames<'a> {
    links: HashMap<&'a str, &'a str>,
    snippets: HashMap<&'a str, &'a str>,
}

impl<'a> LibraryNames<'a> {
    fn new(links: &'a [Quicklink], snippets: &'a [Snippet]) -> Self {
        Self {
            links: links
                .iter()
                .map(|q| (q.id.as_str(), q.name.as_str()))
                .collect(),
            snippets: snippets
                .iter()
                .map(|s| (s.id.as_str(), s.name.as_str()))
                .collect(),
        }
    }

    fn resolve(&self, rt: &SharedRuntime, id: &str) -> (String, String) {
        if let Some(name) = rt.apps.find_name_by_id(id) {
            return (name, "Application".into());
        }
        let known = match id {
            "mode:clipboard" => Some(("Clipboard History", "Command")),
            "mode:files" => Some(("Search Files", "Command")),
            "mode:window_mgr" => Some(("Window Management", "Command")),
            "mode:kill_process" => Some(("Kill Process", "Command")),
            "mode:snippets" => Some(("Snippets", "Command")),
            "mode:quicklinks" => Some(("Quicklinks", "Command")),
            "mode:plugins" => Some(("Plugins", "Command")),
            "mode:ai_chat" => Some(("Ask AI", "Command")),
            "sys:settings" => Some(("Wincast Settings", "Command")),
            "sys:lock" => Some(("Lock Screen", "System")),
            "sys:sleep" => Some(("Sleep", "System")),
            "sys:toggle_theme" => Some(("Toggle Dark / Light Mode", "System")),
            "sys:media_play_pause" => Some(("Play / Pause Media", "System")),
            "sys:media_next" => Some(("Next Track", "System")),
            "sys:media_prev" => Some(("Previous Track", "System")),
            "sys:volume_mute" => Some(("Mute / Unmute Volume", "System")),
            "sys:task_manager" => Some(("Open Task Manager", "System")),
            "wm:left_half" => Some(("Window: Left Half", "Window")),
            "wm:right_half" => Some(("Window: Right Half", "Window")),
            "wm:top_half" => Some(("Window: Top Half", "Window")),
            "wm:bottom_half" => Some(("Window: Bottom Half", "Window")),
            "wm:first_third" => Some(("Window: First Third", "Window")),
            "wm:center_third" => Some(("Window: Center Third", "Window")),
            "wm:last_third" => Some(("Window: Last Third", "Window")),
            "wm:first_two_thirds" => Some(("Window: First Two Thirds", "Window")),
            "wm:last_two_thirds" => Some(("Window: Last Two Thirds", "Window")),
            "wm:center_70" => Some(("Window: Center (70%)", "Window")),
            "wm:maximize" => Some(("Window: Maximize", "Window")),
            "wm:next_monitor" => Some(("Window: Next Monitor", "Window")),
            "wm:prev_monitor" => Some(("Window: Previous Monitor", "Window")),
            "wm:next_desktop" => Some(("Desktop: Next Desktop", "Desktop")),
            "wm:prev_desktop" => Some(("Desktop: Previous Desktop", "Desktop")),
            "wm:new_desktop" => Some(("Desktop: New Desktop", "Desktop")),
            "wm:close_desktop" => Some(("Desktop: Close Desktop", "Desktop")),
            "wm:move_next_desktop" => Some(("Desktop: Move Window to Next", "Desktop")),
            "wm:move_prev_desktop" => Some(("Desktop: Move Window to Previous", "Desktop")),
            _ => None,
        };
        if let Some((t, k)) = known {
            return (t.to_string(), k.to_string());
        }
        if let Some((name, _)) = crate::plugins::describe(id) {
            return (name, "Plugin".into());
        }
        let link_id = crate::providers::quicklinks::decode_quicklink_item_id(id).unwrap_or(id);
        if let Some(name) = self.links.get(link_id) {
            return ((*name).into(), "Quicklink".into());
        }
        let snippet_id = id.strip_prefix("snippet:").unwrap_or(id);
        if let Some(name) = self.snippets.get(snippet_id) {
            return ((*name).into(), "Snippet".into());
        }
        (id.to_string(), "Item".into())
    }
}

pub fn refresh_settings_lists(rt: &Arc<SharedRuntime>, win: &AppWindow) {
    let settings = rt.settings_snapshot();
    let (hotkeys, quicklinks, snippets) = {
        let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
        (
            storage.list_hotkeys().unwrap_or_default(),
            storage.list_quicklinks().unwrap_or_default(),
            storage.list_snippets().unwrap_or_default(),
        )
    };

    let names = LibraryNames::new(&quicklinks, &snippets);
    let fav_rows: Vec<UiFavoriteItem> = settings
        .favorites
        .iter()
        .map(|id| {
            let (title, kind) = names.resolve(rt, id);
            UiFavoriteItem {
                id: SharedString::from(id.as_str()),
                title: SharedString::from(title),
                kind: SharedString::from(kind),
            }
        })
        .collect();
    win.set_settings_favorites(ModelRc::new(VecModel::from(fav_rows)));

    let mut alias_rows: Vec<UiAliasItem> = settings
        .aliases
        .iter()
        .map(|(item_id, alias)| {
            let (title, _) = names.resolve(rt, item_id);
            UiAliasItem {
                item_id: SharedString::from(item_id.as_str()),
                title: SharedString::from(title),
                alias: SharedString::from(alias.as_str()),
            }
        })
        .collect();
    alias_rows.sort_by(|a, b| a.alias.as_str().cmp(b.alias.as_str()));
    win.set_settings_aliases(ModelRc::new(VecModel::from(alias_rows)));

    let hk_rows: Vec<UiGlobalHotkeyItem> = hotkeys
        .into_iter()
        .map(|b| {
            let (title, _) = names.resolve(rt, &b.target_id);
            UiGlobalHotkeyItem {
                id: SharedString::from(b.id),
                target_type: SharedString::from(b.target_type),
                target_id: SharedString::from(b.target_id),
                title: SharedString::from(title),
                shortcut: SharedString::from(b.display),
            }
        })
        .collect();
    win.set_settings_global_hotkeys(ModelRc::new(VecModel::from(hk_rows)));

    let ql_rows: Vec<UiQuicklinkItem> = quicklinks
        .into_iter()
        .map(|q| UiQuicklinkItem {
            id: SharedString::from(q.id),
            name: SharedString::from(q.name),
            keyword: SharedString::from(q.keyword),
            template: SharedString::from(q.template),
        })
        .collect();
    win.set_settings_quicklinks(ModelRc::new(VecModel::from(ql_rows)));

    let sn_rows: Vec<UiSnippetItem> = snippets
        .into_iter()
        .map(|s| UiSnippetItem {
            id: SharedString::from(s.id),
            name: SharedString::from(s.name),
            keyword: SharedString::from(s.keyword),
            body: SharedString::from(s.body),
        })
        .collect();
    win.set_settings_snippets(ModelRc::new(VecModel::from(sn_rows)));
}
