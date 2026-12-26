mod ai_stream;
mod dock;
mod inspector;
mod symbols;
#[cfg(test)]
mod tests;

pub use ai_stream::{
    handle_ai_clear_answer, handle_ai_copy_answer, handle_ai_paste_answer, handle_ai_regenerate,
    set_ai_response_with_blocks, start_ai_canvas_stream,
};
pub use dock::{handle_launch_dock_item, handle_reorder_dock_item, refresh_favorites_dock};
pub use inspector::{
    apply_inspector_snapshot, clear_inspector_ui, handle_clipboard_filter_selected,
    handle_cycle_clipboard_filter, handle_preview_chip_clicked, resolve_row_swatch,
    sync_action_target_header,
};
pub use symbols::{create_window, release_symbols};

use slint::{Model, ModelRc, VecModel};

/// A list for the window. The one already shown is kept when it holds the same rows, because a new
/// model makes Slint build and paint every entry again.
pub fn model_of<T: Clone + PartialEq + 'static>(shown: ModelRc<T>, rows: Vec<T>) -> ModelRc<T> {
    if shown.row_count() == rows.len() && shown.iter().zip(&rows).all(|(old, new)| old == *new) {
        return shown;
    }
    ModelRc::new(VecModel::from(rows))
}
