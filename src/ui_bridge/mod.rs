mod ai_stream;
mod dock;
mod inspector;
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
