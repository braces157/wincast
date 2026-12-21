use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use slint::ComponentHandle;

use crate::AppWindow;
use crate::app_state::{
    SharedRuntime, UiState, enter_mode, execute_selected_action, filter_actions, handle_back,
    handle_copy_preview, handle_cycle_file_filter, handle_dispatch_key_chord, handle_escape,
    handle_pop_folder_scope, handle_query_changed, handle_tab, handle_trigger_action_shortcut,
    is_simple_collapsed, sync_selection_ui,
};
use crate::core::types::ViewMode;
use crate::settings_ui::open_settings_tab;
use crate::ui_bridge::{
    handle_ai_clear_answer, handle_ai_copy_answer, handle_ai_paste_answer, handle_ai_regenerate,
    handle_clipboard_filter_selected, handle_cycle_clipboard_filter, handle_launch_dock_item,
    handle_preview_chip_clicked, handle_reorder_dock_item,
};

pub(super) fn wire_callbacks(app: &AppWindow, rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>) {
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_query_changed(move |text| {
            if let Some(win) = w.upgrade() {
                handle_query_changed(&rt, &ui, &win, text.to_string());
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_select_index(move |idx| {
            if let Some(win) = w.upgrade() {
                ui.borrow_mut().selected_index = idx.max(0) as usize;
                sync_selection_ui(&rt, &ui, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_activate_selected(move || execute_selected_action(&rt, &ui, &w, None));
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_execute_action(move |action_id| {
            execute_selected_action(&rt, &ui, &w, Some(action_id.to_string()));
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_toggle_action_panel(move || {
            if let Some(win) = w.upgrade() {
                if is_simple_collapsed(&rt, &win) {
                    return;
                }
                let open = !win.get_action_panel_open();
                win.set_action_panel_open(open);
                if open {
                    win.set_action_filter(slint::SharedString::new());
                    filter_actions(&ui, &win, "");
                } else {
                    win.invoke_focus_input();
                }
            }
        });
    }
    {
        let (ui, w) = (Rc::clone(ui), app.as_weak());
        app.on_action_filter_changed(move |text| {
            if let Some(win) = w.upgrade() {
                filter_actions(&ui, &win, text.as_str());
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_escape_pressed(move || {
            if let Some(win) = w.upgrade() {
                handle_escape(&rt, &ui, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_back_clicked(move || {
            if let Some(win) = w.upgrade() {
                handle_back(&rt, &ui, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_pop_folder_scope(move || {
            if let Some(win) = w.upgrade() {
                handle_pop_folder_scope(&rt, &ui, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_tab_pressed(move || {
            if let Some(win) = w.upgrade() {
                handle_tab(&rt, &ui, &w, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_cycle_file_filter(move || {
            if let Some(win) = w.upgrade() {
                handle_cycle_file_filter(&rt, &ui, &win);
            }
        });
    }
    {
        let (ui, w) = (Rc::clone(ui), app.as_weak());
        app.on_copy_preview_clicked(move || {
            if let Some(win) = w.upgrade() {
                handle_copy_preview(&ui, &w, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_fallback_search_files(move || {
            if let Some(win) = w.upgrade() {
                let q = win.get_query().to_string();
                enter_mode(&rt, &ui, &win, ViewMode::Files, q);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_fallback_ask_ai(move || {
            if let Some(win) = w.upgrade() {
                let q = win.get_query().to_string();
                enter_mode(&rt, &ui, &win, ViewMode::AiChat, q);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_trigger_action_shortcut(move |chord| {
            handle_trigger_action_shortcut(&rt, &ui, &w, chord.as_str());
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_dispatch_key_chord(move |chord| {
            handle_dispatch_key_chord(&rt, &ui, &w, chord.as_str())
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_clipboard_filter_selected(move |idx| {
            if let Some(win) = w.upgrade() {
                handle_clipboard_filter_selected(&rt, &ui, &win, idx);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_cycle_clipboard_filter(move |forward| {
            if let Some(win) = w.upgrade() {
                handle_cycle_clipboard_filter(&rt, &ui, &win, forward);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_preview_chip_clicked(move |kind, payload| {
            if let Some(win) = w.upgrade() {
                handle_preview_chip_clicked(&rt, &ui, &w, &win, kind.as_str(), payload.as_str());
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_launch_dock_item(move |idx| {
            if idx >= 0 {
                handle_launch_dock_item(&rt, &ui, &w, idx as usize);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_reorder_dock_item(move |from_idx, to_idx| {
            if from_idx >= 0 && to_idx >= 0 {
                handle_reorder_dock_item(&rt, &ui, &w, from_idx as usize, to_idx as usize);
            }
        });
    }
    {
        let (rt, w) = (Arc::clone(rt), app.as_weak());
        app.on_customize_favorites(move || {
            if let Some(win) = w.upgrade() {
                open_settings_tab(&rt, &win, 2);
            }
        });
    }
    {
        let (ui, w) = (Rc::clone(ui), app.as_weak());
        app.on_ai_copy_answer(move || {
            if let Some(win) = w.upgrade() {
                handle_ai_copy_answer(&ui, &w, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_ai_paste_answer(move || {
            if let Some(win) = w.upgrade() {
                handle_ai_paste_answer(&rt, &ui, &w, &win);
            }
        });
    }
    {
        let (rt, w) = (Arc::clone(rt), app.as_weak());
        app.on_ai_regenerate(move || {
            if let Some(win) = w.upgrade() {
                handle_ai_regenerate(&rt, &w, &win);
            }
        });
    }
    {
        let (rt, w) = (Arc::clone(rt), app.as_weak());
        app.on_ai_clear_answer(move || {
            if let Some(win) = w.upgrade() {
                handle_ai_clear_answer(&rt, &win);
            }
        });
    }
    {
        let w = app.as_weak();
        app.on_focus_search_input(move || {
            if let Some(win) = w.upgrade() {
                win.invoke_focus_input();
            }
        });
    }
}
