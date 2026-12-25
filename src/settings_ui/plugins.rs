use super::{flash_settings_status, persist_settings};
use crate::app_state::{SharedRuntime, UiState, handle_query_changed, show_toast};
use crate::core::settings::AppSettings;
use crate::plugins::{self, Group, PLUGINS, Plugin};
use crate::{AppWindow, UiPluginRow};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

/// Flips one plugin, saves the choice and applies it. Returns whether it is now on.
pub(crate) fn toggle_plugin(rt: &Arc<SharedRuntime>, plugin: &Plugin) -> anyhow::Result<bool> {
    let settings = rt.settings_snapshot();
    let on = !(settings.plugins_enabled && plugins::is_on(&settings, plugin));
    set_plugins(rt, |next| switch_plugins(next, [plugin.id.to_owned()], on))?;
    Ok(on)
}

/// Turns the named plugins on or off.
///
/// While the master switch is off, every plugin shows as off. Turning some on then turns the
/// master switch on as well, and the others stay off, just as they were shown.
fn switch_plugins(settings: &mut AppSettings, ids: impl IntoIterator<Item = String>, on: bool) {
    if on && !settings.plugins_enabled {
        settings.plugins_enabled = true;
        settings
            .plugins
            .extend(PLUGINS.iter().map(|plugin| (plugin.id.to_owned(), false)));
    }
    settings.plugins.extend(ids.into_iter().map(|id| (id, on)));
}

fn set_plugins(rt: &Arc<SharedRuntime>, edit: impl FnOnce(&mut AppSettings)) -> anyhow::Result<()> {
    let mut next = rt.settings_snapshot();
    edit(&mut next);
    persist_settings(rt, &next)?;
    let on = plugins::enabled_set(&next);
    rt.engine.update_prefs(|prefs| prefs.plugins = on);
    plugins::release_caches();
    Ok(())
}

fn matches_filter(plugin: &Plugin, filter: &str) -> bool {
    let haystack = format!(
        "{} {} {} {}",
        plugin.name,
        plugin.about,
        plugin.triggers.join(" "),
        plugin.group.label()
    )
    .to_lowercase();
    filter
        .to_lowercase()
        .split_whitespace()
        .all(|word| haystack.contains(word))
}

/// Rows of the Plugins tab: `group` is 0 for all, or 1 + the index into `Group::ALL`.
fn plugin_rows(settings: &AppSettings, group: i32, filter: &str) -> Vec<UiPluginRow> {
    let on = plugins::enabled_set(settings);
    let wanted = usize::try_from(group - 1)
        .ok()
        .and_then(|index| Group::ALL.get(index));
    let mut rows = Vec::with_capacity(PLUGINS.len());
    for section in Group::ALL {
        if wanted.is_some_and(|wanted| *wanted != section) {
            continue;
        }
        let mut heading = section.label();
        for (index, plugin) in PLUGINS.iter().enumerate() {
            if plugin.group != section || !matches_filter(plugin, filter) {
                continue;
            }
            rows.push(UiPluginRow {
                id: plugin.id.into(),
                name: plugin.name.into(),
                about: plugin.about.into(),
                example: plugin.example.into(),
                icon_key: plugin.icon.into(),
                heading: std::mem::take(&mut heading).into(),
                enabled: on.contains(index),
            });
        }
    }
    rows
}

pub(super) fn refresh_plugin_list(rt: &Arc<SharedRuntime>, win: &AppWindow) {
    let settings = rt.settings_snapshot();
    let rows = plugin_rows(
        &settings,
        win.get_settings_plugin_group(),
        win.get_settings_plugin_filter().as_str(),
    );
    win.set_settings_plugins(ModelRc::new(VecModel::from(rows)));
    sync_summary(&settings, win);
}

fn sync_summary(settings: &AppSettings, win: &AppWindow) {
    let on = plugins::enabled_set(settings).len();
    win.set_settings_plugins_enabled(settings.plugins_enabled);
    win.set_settings_plugins_summary(SharedString::from(format!("{on} of {} on", PLUGINS.len())));
}

/// Updates the switches in place so the list keeps its scroll position.
fn sync_switches(rt: &Arc<SharedRuntime>, win: &AppWindow) {
    let settings = rt.settings_snapshot();
    let on = plugins::enabled_set(&settings);
    let model = win.get_settings_plugins();
    for index in 0..model.row_count() {
        let Some(mut row) = model.row_data(index) else {
            continue;
        };
        let enabled = plugins::index_of(row.id.as_str()).is_some_and(|plugin| on.contains(plugin));
        if row.enabled != enabled {
            row.enabled = enabled;
            model.set_row_data(index, row);
        }
    }
    sync_summary(&settings, win);
}

pub(super) fn wire(app: &AppWindow, rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>) {
    let apply = {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        move |edit: Box<dyn FnOnce(&mut AppSettings)>| {
            let Some(win) = w.upgrade() else { return };
            match set_plugins(&rt, edit) {
                Ok(()) => {
                    sync_switches(&rt, &win);
                    flash_settings_status(&ui, &w, &win, "Saved");
                }
                Err(err) => show_toast(&ui, &w, &win, &format!("Save failed: {err}"), true),
            }
        }
    };
    let apply = Rc::new(apply);
    {
        let apply = Rc::clone(&apply);
        app.on_settings_plugin_toggled(move |id, on| {
            let id = id.to_string();
            if plugins::index_of(&id).is_some() {
                apply(Box::new(move |next| switch_plugins(next, [id], on)));
            }
        });
    }
    {
        let apply = Rc::clone(&apply);
        app.on_settings_plugins_master_toggled(move |on| {
            apply(Box::new(move |next| next.plugins_enabled = on));
        });
    }
    {
        let (apply, w) = (Rc::clone(&apply), app.as_weak());
        app.on_settings_plugins_set_shown(move |on| {
            let Some(win) = w.upgrade() else { return };
            let shown: Vec<String> = win
                .get_settings_plugins()
                .iter()
                .map(|row| row.id.to_string())
                .collect();
            apply(Box::new(move |next| switch_plugins(next, shown, on)));
        });
    }
    {
        let (rt, w) = (Arc::clone(rt), app.as_weak());
        app.on_settings_plugins_filter_changed(move || {
            if let Some(win) = w.upgrade() {
                refresh_plugin_list(&rt, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_plugin_try(move |example| {
            let Some(win) = w.upgrade() else { return };
            super::close_settings_view(&rt, &win);
            crate::app_state::reset_to_root_state(&rt, &ui, &win, false);
            win.set_query(example.clone());
            handle_query_changed(&rt, &ui, &win, example.to_string());
            win.invoke_focus_at_end();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_group_filter_and_reflect_saved_switches() {
        let mut settings = AppSettings::default();
        let all = plugin_rows(&settings, 0, "");
        assert_eq!(all.len(), PLUGINS.len());
        let headings: Vec<_> = all
            .iter()
            .filter(|row| !row.heading.is_empty())
            .map(|row| row.heading.to_string())
            .collect();
        assert_eq!(headings, Group::ALL.map(|group| group.label().to_owned()));

        let text = plugin_rows(&settings, 2, "");
        assert!(!text.is_empty() && text.len() < all.len());
        assert_eq!(text[0].heading.as_str(), Group::Text.label());

        let base64 = plugin_rows(&settings, 0, "BASE64");
        assert_eq!(base64[0].id.as_str(), "base64");
        assert!(base64[0].enabled);
        settings.plugins.insert("base64".into(), false);
        assert!(!plugin_rows(&settings, 0, "base64")[0].enabled);

        settings.plugins_enabled = false;
        assert!(plugin_rows(&settings, 0, "").iter().all(|row| !row.enabled));
    }

    #[test]
    fn turning_one_on_while_all_are_off_leaves_the_others_off() {
        let mut settings = AppSettings {
            plugins_enabled: false,
            ..Default::default()
        };
        switch_plugins(&mut settings, ["emoji".to_owned()], true);
        let on = plugins::enabled_set(&settings);
        assert!(on.len() == 1 && on.contains(plugins::index_of("emoji").unwrap()));

        switch_plugins(&mut settings, ["emoji".to_owned()], false);
        assert_eq!(plugins::enabled_set(&settings).len(), 0);
    }
}
