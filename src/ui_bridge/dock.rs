use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use slint::{Image, Model, SharedString, Weak};

use super::model_of;
use crate::app_state::{
    SharedRuntime, UiState, effective_scale_factor, handle_outcome, physical_icon_px,
    rgba_to_image_sized, show_toast, submit_query,
};
use crate::core::storage::Storage;
use crate::core::types::{ExecEnv, IconSource};
use crate::inspector::build_favorites_dock;
use crate::{AppWindow, UiDockItem};

pub fn refresh_favorites_dock(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
    win_weak: &Weak<AppWindow>,
) {
    let settings = rt
        .settings
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let candidates = build_favorites_dock(rt, &settings);

    let dpr = effective_scale_factor(rt, win);
    let dock_px = physical_icon_px(40.0, dpr);
    let mut targets = Vec::with_capacity(candidates.len());
    let mut rows = Vec::with_capacity(candidates.len());
    let mut icon_jobs: Vec<(usize, String, String)> = Vec::new();

    for (idx, c) in candidates.into_iter().enumerate() {
        let (icon, has_icon, icon_key) = match &c.icon_source {
            IconSource::ShellPath(p) => rt.icons.get_cached(p).map_or_else(
                || {
                    icon_jobs.push((idx, p.clone(), c.id.clone()));
                    (Image::default(), false, "open_window".to_string())
                },
                |hit| (rgba_to_image_sized(&hit, dock_px), true, String::new()),
            ),
            IconSource::Symbol(s) => (Image::default(), false, s.clone()),
            _ => (Image::default(), false, "script".to_string()),
        };
        rows.push(UiDockItem {
            id: SharedString::from(c.id.as_str()),
            provider_id: SharedString::from(c.provider_id),
            title: SharedString::from(c.title.as_str()),
            icon,
            has_icon,
            icon_key: SharedString::from(icon_key),
            slot_hint: SharedString::from(c.slot_hint.as_str()),
        });
        targets.push(c.into_launch_target());
    }

    ui.borrow_mut().dock_targets = targets;
    win.set_dock_items(model_of(win.get_dock_items(), rows));

    for (dock_idx, key, expected_id) in icon_jobs {
        let w_weak = win_weak.clone();
        rt.icons.request(
            key,
            Box::new(move |maybe_rgba| {
                let Some(rgba) = maybe_rgba else { return };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = w_weak.upgrade() else { return };
                    let model = w.get_dock_items();
                    if let Some(mut row) = model.row_data(dock_idx)
                        && row.id.as_str() == expected_id
                    {
                        row.icon = rgba_to_image_sized(&rgba, dock_px);
                        row.has_icon = true;
                        model.set_row_data(dock_idx, row);
                    }
                });
            }),
        );
    }
}

pub fn handle_launch_dock_item(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    idx: usize,
) {
    let Some(win) = win_weak.upgrade() else {
        return;
    };
    let target = ui.borrow().dock_targets.get(idx).cloned();
    let Some((item_id, provider_id)) = target else {
        return;
    };
    let env = ExecEnv::new(
        rt.host.previous_hwnd(),
        Arc::clone(&rt.storage),
        Storage::data_dir(),
    )
    .with_target_monitor(rt.host.active_monitor());
    match rt.engine.execute(provider_id, &item_id, "", &env) {
        Ok(outcome) => handle_outcome(rt, ui, win_weak, &win, outcome),
        Err(err) => show_toast(ui, win_weak, &win, &format!("Error: {err}"), true),
    }
}

pub fn handle_reorder_dock_item(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    from_idx: usize,
    to_idx: usize,
) {
    let Some(win) = win_weak.upgrade() else {
        return;
    };
    let visible_ids: Vec<String> = ui
        .borrow()
        .dock_targets
        .iter()
        .map(|(id, _)| id.clone())
        .collect();

    let mut next = rt
        .settings
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if !visible_ids.iter().any(|id| next.is_favorite(id)) {
        // The dock is only showing Day-1 starter placeholders; never promote
        // them into persisted favorites from a reorder gesture.
        return;
    }
    if !next.reorder_dock_favorites(&visible_ids, from_idx, to_idx) {
        return;
    }

    let save_res = {
        let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
        next.save(&storage)
    };
    if let Err(err) = save_res {
        show_toast(ui, win_weak, &win, &format!("Save failed: {err}"), true);
        return;
    }

    rt.engine
        .update_prefs(|p| p.favorites = next.favorites.clone());
    *rt.settings.write().unwrap_or_else(|e| e.into_inner()) = next;
    refresh_favorites_dock(rt, ui, &win, win_weak);
    crate::settings_ui::refresh_settings_lists(rt, &win);

    if win.get_query().is_empty() && win.get_mode_label().is_empty() {
        submit_query(rt, ui, &win, String::new());
    }
}
