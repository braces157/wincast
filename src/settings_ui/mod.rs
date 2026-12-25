mod general;
mod hotkeys_library;
mod lifecycle;
mod lists;
mod plugins;
mod projection;
mod runtime_apply;
mod search_ai;
#[cfg(test)]
mod tests;

use crate::AppWindow;
use crate::app_state::{SharedRuntime, UiState};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

pub use lifecycle::{
    close_settings_view, flash_settings_status, open_settings_tab, open_settings_view,
    start_assign_hotkey_for_item, start_set_alias_for_item,
};
pub use lists::{refresh_settings_lists, resolve_item_title_and_kind};
pub(crate) use plugins::toggle_plugin;
pub use projection::{
    ai_config_from_settings, build_ui_settings_state, default_model_and_endpoint_for_provider,
    provider_index_from_str, provider_str_from_index,
};
pub(crate) use runtime_apply::persist_settings;
pub use runtime_apply::{apply_settings_to_runtime, register_saved_global_hotkeys};

pub fn wire_settings_callbacks(
    app: &AppWindow,
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
) {
    lifecycle::wire(app, rt);
    general::wire(app, rt, ui);
    search_ai::wire(app, rt, ui);
    hotkeys_library::wire(app, rt, ui);
    plugins::wire(app, rt, ui);
}
