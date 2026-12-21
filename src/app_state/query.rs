use super::icons::{PendingIconJob, request_icons, resolve_icon};
use super::{
    SharedRuntime, UiState, effective_scale_factor, physical_icon_px,
    sync_window_geometry_for_window, sync_window_geometry_with_settings,
};
use crate::core::engine::QueryResponse;
use crate::core::section_for_provider;
use crate::core::settings::Keybinds;
use crate::core::types::{ActionItem, ResultItem, ViewMode};
use crate::inspector::build_inspector_for_item;
use crate::ui_bridge::{
    apply_inspector_snapshot, clear_inspector_ui, refresh_favorites_dock, resolve_row_swatch,
    sync_action_target_header,
};
use crate::{AppWindow, UiActionItem, UiResultItem};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

pub(super) fn clear_results(ui: &RefCell<UiState>, win: &AppWindow) {
    let model = {
        let mut st = ui.borrow_mut();
        st.results.clear();
        st.selected_index = 0;
        st.all_actions.clear();
        st.result_model.clone()
    };
    model.set_vec(Vec::new());
    win.set_results(ModelRc::from(model));
    win.set_selected_index(0);
    win.set_is_loading(false);
    win.set_breadcrumb_text(SharedString::new());
    win.set_actions(ModelRc::default());
    win.set_primary_action_label("Open".into());
    clear_inspector_ui(win);
}

pub fn submit_query(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
    raw: String,
) {
    let mode = ui.borrow().mode.clone();
    let generation = rt
        .worker
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|worker| worker.submit(raw, mode));
    if let Some(generation) = generation {
        {
            let mut st = ui.borrow_mut();
            st.current_gen = generation;
            st.accept_responses = true;
        }
        win.set_is_loading(true);
    }
}

fn breadcrumb(mode: &ViewMode, empty: bool, count: usize) -> SharedString {
    let (one, many) = match mode {
        ViewMode::AiChat => return SharedString::new(),
        ViewMode::Clipboard => ("item", "items"),
        ViewMode::KillProcess => ("process", "processes"),
        ViewMode::SmartPaste => ("transform", "transforms"),
        _ if !empty && count > 0 => ("result", "results"),
        _ => return SharedString::new(),
    };
    let label = if count == 1 { one } else { many };
    format!("· {count} {label}").into()
}

pub fn apply_query_response(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    resp: QueryResponse,
) {
    let Some(win) = win_weak.upgrade() else {
        return;
    };
    let expected_gen = resp.generation;
    let pending: Vec<PendingIconJob>;
    {
        let st = ui.borrow();
        if !st.accept_responses || resp.generation < st.current_gen {
            return;
        }
        drop(st);
        let settings = rt.settings_snapshot();
        if settings.simple_mode
            && resp.mode.is_root()
            && resp.is_empty_query
            && win.get_query().is_empty()
        {
            clear_results(ui, &win);
            win.set_mode_label(SharedString::from(resp.mode.label()));
            win.set_placeholder_text(SharedString::from(resp.mode.placeholder()));
            win.set_is_split_mode(false);
            win.set_show_file_filter(false);
            sync_window_geometry_with_settings(rt, &win, &settings);
            return;
        }
        let dpr = effective_scale_factor(rt, &win);
        let row_icon_px = physical_icon_px(if settings.compact_density { 24.0 } else { 28.0 }, dpr);
        let row_thumb_px =
            physical_icon_px(if settings.compact_density { 20.0 } else { 24.0 }, dpr);
        let mut rows = Vec::with_capacity(resp.results.len());
        let mut icon_jobs = Vec::new();
        let mut last_sec = "";
        let mut section_count_before: i32 = 0;
        for (idx, item) in resp.results.iter().enumerate() {
            let (icon, has_icon, icon_text) = resolve_icon(
                rt,
                &item.icon,
                idx,
                &item.id,
                row_icon_px,
                row_thumb_px,
                &mut icon_jobs,
            );
            let sec = if resp.mode.is_root() {
                if idx < resp.favorite_count {
                    "Favorites"
                } else if idx < resp.favorite_count + resp.suggestion_count {
                    "Suggestions"
                } else if !resp.is_empty_query {
                    match item.provider_id {
                        "calculator" => "Calculator",
                        "files" => "Files",
                        _ => "Results",
                    }
                } else {
                    section_for_provider(item.provider_id, &item.badge)
                }
            } else {
                section_for_provider(item.provider_id, &item.badge)
            };
            let section = if sec != last_sec {
                last_sec = sec;
                sec
            } else {
                ""
            };
            let is_favorite = settings.is_favorite(&item.id);
            let alias = settings
                .aliases
                .get(&item.id)
                .map(String::as_str)
                .unwrap_or("");
            let (swatch_color, has_swatch) = resolve_row_swatch(item);
            let display_title = if item.provider_id == "calculator" {
                crate::inspector::format_value_with_commas(&item.title)
            } else {
                item.title.clone()
            };
            rows.push(UiResultItem {
                id: item.id.as_str().into(),
                title: display_title.as_str().into(),
                subtitle: item.subtitle.as_str().into(),
                badge: item.badge.as_str().into(),
                section: section.into(),
                section_count_before,
                icon,
                has_icon,
                icon_text,
                provider_id: item.provider_id.into(),
                is_calculator: item.provider_id == "calculator",
                is_favorite,
                alias: alias.into(),
                swatch_color,
                has_swatch,
            });
            if !section.is_empty() {
                section_count_before += 1;
            }
        }
        let result_count = rows.len();
        let model = {
            let mut st = ui.borrow_mut();
            st.results = resp.results;
            st.selected_index = 0;
            st.result_model.clone()
        };
        model.set_vec(rows);
        win.set_results(ModelRc::from(model));
        win.set_selected_index(0);
        win.set_is_loading(false);
        win.set_mode_label(SharedString::from(resp.mode.label()));
        win.set_placeholder_text(SharedString::from(resp.mode.placeholder()));
        win.set_is_split_mode(resp.mode.is_split_mode());
        win.set_show_file_filter(matches!(resp.mode, ViewMode::Files));
        win.set_breadcrumb_text(breadcrumb(&resp.mode, resp.is_empty_query, result_count));
        pending = icon_jobs;
    }

    if resp.mode.is_root() && resp.is_empty_query {
        refresh_favorites_dock(rt, ui, &win, win_weak);
    }
    sync_window_geometry_for_window(rt, &win);

    request_icons(rt, win_weak, expected_gen, pending);

    sync_selection_ui(rt, ui, &win);
}

fn apply_custom_keybinds(kb: &Keybinds, actions: &[ActionItem]) -> Vec<ActionItem> {
    actions
        .iter()
        .cloned()
        .map(|mut a| {
            if let Some(custom) = kb.shortcut_for_action(&a.id) {
                a.shortcut = custom.to_string();
            }
            a
        })
        .collect()
}

fn supports_pin_and_hotkey(item: &ResultItem) -> bool {
    matches!(
        item.provider_id,
        "apps" | "system_commands" | "window_commands" | "quicklinks"
    ) && !matches!(item.id.as_str(), "ql:manage" | "snip:manage")
}

pub fn sync_selection_ui(rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>, win: &AppWindow) {
    let settings = rt.settings_snapshot();
    let (mode, item_opt, resolved_actions) = {
        let mut st = ui.borrow_mut();
        let item_opt = st.results.get(st.selected_index).cloned();
        let resolved = if let Some(ref item) = item_opt {
            let mut base = item.actions.clone();
            if supports_pin_and_hotkey(item) {
                let fav_title = if settings.is_favorite(&item.id) {
                    "Remove from Favorites"
                } else {
                    "Add to Favorites"
                };
                if !base.iter().any(|a| a.id == "toggle_favorite") {
                    base.push(ActionItem::new("toggle_favorite", fav_title, "Ctrl+D"));
                }
                if !base.iter().any(|a| a.id == "assign_hotkey") {
                    base.push(ActionItem::new(
                        "assign_hotkey",
                        "Assign Global Hotkey",
                        "Ctrl+H",
                    ));
                }
                if !base.iter().any(|a| a.id == "set_alias") {
                    base.push(ActionItem::new("set_alias", "Set Custom Alias", ""));
                }
            }
            let r = apply_custom_keybinds(&settings.keybinds, &base);
            st.all_actions = r.clone();
            r
        } else {
            st.all_actions.clear();
            Vec::new()
        };
        (st.mode.clone(), item_opt, resolved)
    };

    let Some(item) = item_opt else {
        rt.icons.next_preview_gen();
        win.set_actions(ModelRc::default());
        win.set_primary_action_label(SharedString::from("Open"));
        win.set_action_target_title(SharedString::new());
        win.set_action_target_subtitle(SharedString::new());
        clear_inspector_ui(win);
        return;
    };

    let primary = resolved_actions
        .first()
        .map(|a| a.title.as_str())
        .unwrap_or("Open");
    win.set_primary_action_label(SharedString::from(primary));
    set_actions_model(win, &resolved_actions, "");
    sync_action_target_header(rt, win, &item);

    let wants_inspector = !win.get_settings_open()
        && (mode.is_split_mode()
            || win.get_is_split_mode()
            || (mode.is_root() && settings.show_root_preview && !settings.simple_mode));
    if !wants_inspector {
        rt.icons.next_preview_gen();
        clear_inspector_ui(win);
        return;
    }

    let snap = build_inspector_for_item(rt, &item, &settings);
    apply_inspector_snapshot(rt, win, &snap);
    if item.provider_id == "smart_paste"
        && item.id == crate::providers::smart_paste::ITEM_TRANSLATE_FAST
        && snap.loading
        && !snap.text.trim().is_empty()
    {
        schedule_smart_paste_translate_preview(rt, win, snap.text);
    }
}

fn schedule_smart_paste_translate_preview(
    rt: &Arc<SharedRuntime>,
    win: &AppWindow,
    source: String,
) {
    let preview_gen = rt.icons.next_preview_gen();
    let rt_icons = Arc::clone(&rt.icons);
    let w_weak = win.as_weak();
    let src_len = source.chars().count();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        if !rt_icons.is_preview_gen_current(preview_gen) {
            return;
        }
        let outcome = crate::providers::smart_paste::translate_to_english_cached(&source);
        let _ = slint::invoke_from_event_loop(move || {
            if !rt_icons.is_preview_gen_current(preview_gen) {
                return;
            }
            let Some(w) = w_weak.upgrade() else { return };
            w.set_preview_loading(false);
            match outcome {
                Ok(res) => {
                    let out_len = res.translated.chars().count();
                    w.set_preview_text(SharedString::from(res.translated.as_str()));
                    w.set_preview_copyable(true);
                    let meta = vec![
                        crate::UiMetaRow {
                            label: "Detected".into(),
                            value: res.detected_lang_name.into(),
                        },
                        crate::UiMetaRow {
                            label: "Engine".into(),
                            value: "Google Translate".into(),
                        },
                        crate::UiMetaRow {
                            label: "Length".into(),
                            value: format!("{src_len} → {out_len} chars").into(),
                        },
                    ];
                    w.set_preview_meta(ModelRc::new(VecModel::from(meta)));
                }
                Err(err) => {
                    let meta = vec![
                        crate::UiMetaRow {
                            label: "Engine".into(),
                            value: "Google Translate".into(),
                        },
                        crate::UiMetaRow {
                            label: "Status".into(),
                            value: format!("Error: {err}").into(),
                        },
                    ];
                    w.set_preview_meta(ModelRc::new(VecModel::from(meta)));
                }
            }
        });
    });
}

pub fn filter_actions(ui: &Rc<RefCell<UiState>>, win: &AppWindow, filter: &str) {
    set_actions_model(win, &ui.borrow().all_actions, filter);
    win.set_selected_action_index(0);
}

fn set_actions_model(win: &AppWindow, actions: &[ActionItem], filter: &str) {
    let q = filter.trim().to_lowercase();
    let rows: Vec<UiActionItem> = actions
        .iter()
        .filter(|a| {
            q.is_empty() || a.title.to_lowercase().contains(&q) || a.id.to_lowercase().contains(&q)
        })
        .map(|a| UiActionItem {
            id: a.id.as_str().into(),
            title: a.title.as_str().into(),
            shortcut: a.shortcut.as_str().into(),
            destructive: a.destructive,
        })
        .collect();
    win.set_actions(ModelRc::new(VecModel::from(rows)));
}
