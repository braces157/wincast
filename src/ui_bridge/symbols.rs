//! The symbols for everything that has no icon of its own: commands, plugins and kinds of results.
//! They are outlines from icon libraries, see `assets/icons/README.md`. `IconBadge` draws them in
//! the color of the theme.

use std::cell::RefCell;
use std::collections::HashMap;

use slint::{ComponentHandle, Image, PlatformError};

use crate::{AppWindow, Symbols};

struct Symbol {
    name: &'static str,
    svg: &'static [u8],
}

macro_rules! symbols {
    ($($name:literal $file:literal)*) => {
        &[$(Symbol {
            name: $name,
            svg: include_bytes!(concat!("../../assets/icons/", $file, ".svg")),
        }),*]
    };
}

static SYMBOLS: &[Symbol] = symbols! {
    // Commands
    "ai"                    "fluent/sparkle_20_regular"
    "files"                 "fluent/folder_20_regular"
    "clipboard"             "fluent/clipboard_text_ltr_20_regular"
    "clipboard_pause"       "fluent/clipboard_clock_20_regular"
    "clipboard_resume"      "fluent/clipboard_checkmark_20_regular"
    "smart_paste"           "fluent/clipboard_paste_20_regular"
    "snippets"              "fluent/text_field_20_regular"
    "quicklinks"            "fluent/link_20_regular"
    "plugin"                "fluent/puzzle_piece_20_regular"
    "settings"              "fluent/settings_20_regular"
    "window"                "fluent/layout_column_two_split_left_20_regular"
    "kill"                  "fluent/dismiss_circle_20_regular"
    "script"                "fluent/script_20_regular"
    "calculator"            "fluent/calculator_20_regular"
    "lock"                  "fluent/lock_closed_20_regular"
    "sleep"                 "fluent/weather_moon_20_regular"
    "power"                 "fluent/power_20_regular"
    "restart"               "fluent/arrow_counterclockwise_20_regular"
    "restart_explorer"      "fluent/arrow_clockwise_20_regular"
    "trash"                 "fluent/bin_recycle_20_regular"
    "theme"                 "fluent/dark_theme_20_regular"
    "apps"                  "fluent/apps_20_regular"
    "refresh"               "fluent/arrow_sync_20_regular"
    "index_rebuild"         "fluent/folder_sync_20_regular"
    "index_fast"            "fluent/flash_20_regular"
    "index_fast_off"        "fluent/flash_off_20_regular"
    "media_play"            "fluent/video_play_pause_20_regular"
    "media_next"            "fluent/next_20_regular"
    "media_previous"        "fluent/previous_20_regular"
    "mute"                  "fluent/speaker_mute_20_regular"
    "task_manager"          "fluent/pulse_square_20_regular"
    "windows_settings"      "fluent/window_settings_20_regular"
    "tools"                 "fluent/wrench_screwdriver_20_regular"
    // Window layouts and desktops
    "snap_left"             "fluent/layout_column_two_focus_left_20_filled"
    "snap_right"            "fluent/layout_column_two_focus_right_20_filled"
    "snap_top"              "fluent/layout_row_two_focus_top_20_filled"
    "snap_bottom"           "fluent/layout_row_two_focus_bottom_20_filled"
    "third_left"            "fluent/layout_column_three_focus_left_20_filled"
    "third_center"          "fluent/layout_column_three_focus_center_20_filled"
    "third_right"           "fluent/layout_column_three_focus_right_20_filled"
    "two_thirds_left"       "fluent/panel_left_focus_right_20_filled_mirrored"
    "two_thirds_right"      "fluent/panel_left_focus_right_20_filled"
    "snap_center"           "fluent/resize_large_20_regular"
    "snap_max"              "fluent/full_screen_maximize_20_regular"
    "monitor_next"          "fluent/desktop_arrow_right_20_regular"
    "monitor_previous"      "fluent/desktop_arrow_right_20_regular_mirrored"
    "desktop_next"          "fluent/arrow_circle_right_20_regular"
    "desktop_previous"      "fluent/arrow_circle_left_20_regular"
    "desktop_new"           "fluent/add_square_20_regular"
    "desktop_close"         "fluent/dismiss_square_20_regular"
    "desktop_move_next"     "fluent/arrow_export_ltr_20_regular"
    "desktop_move_previous" "fluent/arrow_export_rtl_20_regular"
    // Single results
    "open_window"           "fluent/window_20_regular"
    "process"               "fluent/app_generic_20_regular"
    "file"                  "fluent/document_20_regular"
    "image"                 "fluent/image_20_regular"
    "text"                  "fluent/text_description_20_regular"
    "pin"                   "fluent/pin_20_regular"
    "url"                   "fluent/globe_20_regular"
    "clock"                 "fluent/clock_20_regular"
    "translate"             "fluent/translate_20_regular"
    "translate_ai"          "fluent/translate_auto_20_regular"
    "polish"                "fluent/text_grammar_wand_20_regular"
    "summary"               "fluent/text_bullet_list_square_sparkle_20_regular"
    "single_line"           "fluent/text_wrap_off_20_regular"
    // Plugins: everyday
    "emoji"                 "fluent/emoji_20_regular"
    "hourglass"             "fluent/hourglass_20_regular"
    "alarm"                 "fluent/clock_alarm_20_regular"
    "stopwatch"             "fluent/timer_20_regular"
    "todo"                  "fluent/checkbox_checked_20_regular"
    "todo_open"             "fluent/checkbox_unchecked_20_regular"
    "add"                   "fluent/add_square_20_regular"
    "note"                  "fluent/note_20_regular"
    "calendar_add"          "fluent/calendar_add_20_regular"
    "world_clock"           "fluent/globe_clock_20_regular"
    "calendar"              "fluent/calendar_ltr_20_regular"
    "cake"                  "fluent/food_cake_20_regular"
    "percent"               "fluent/text_percent_20_regular"
    "receipt"               "fluent/receipt_20_regular"
    "bank"                  "fluent/building_bank_20_regular"
    "savings"               "fluent/savings_20_regular"
    "dice"                  "phosphor/dice-five-light"
    "coin"                  "phosphor/coin-vertical-light"
    "shuffle"               "fluent/arrow_shuffle_20_regular"
    "lottery"               "fluent/lottery_20_regular"
    // Plugins: text
    "omega"                 "fluent/omega_20_regular"
    "laugh"                 "fluent/emoji_laugh_20_regular"
    "letter_case"           "fluent/text_change_case_20_regular"
    "word_count"            "fluent/text_word_count_20_regular"
    "sort"                  "fluent/text_sort_ascending_20_regular"
    "extract"               "fluent/document_text_extract_20_regular"
    "plain_text"            "fluent/text_clear_formatting_20_regular"
    "scan_text"             "fluent/scan_text_20_regular"
    "read_aloud"            "fluent/read_aloud_20_regular"
    "compare"               "fluent/item_compare_20_regular"
    "replace"               "fluent/text_replace_20_regular"
    "paragraph"             "fluent/text_paragraph_20_regular"
    "pen"                   "fluent/calligraphy_pen_20_regular"
    "signal"                "fluent/communication_20_regular"
    "radio"                 "fluent/walkie_talkie_20_regular"
    "number_words"          "fluent/text_number_format_20_regular"
    "roman"                 "fluent/crown_20_regular"
    "qr"                    "fluent/qr_code_20_regular"
    "flag"                  "fluent/flag_20_regular"
    "beaker"                "fluent/beaker_20_regular"
    // Plugins: developer
    "braces"                "fluent/braces_20_regular"
    "table"                 "fluent/table_20_regular"
    "swap"                  "fluent/arrow_swap_20_regular"
    "link_edit"             "fluent/link_edit_20_regular"
    "code"                  "fluent/code_20_regular"
    "quote"                 "fluent/text_quote_opening_20_regular"
    "token"                 "fluent/shield_keyhole_20_regular"
    "fingerprint"           "fluent/fingerprint_20_regular"
    "id"                    "fluent/number_symbol_square_20_regular"
    "password"              "fluent/password_20_regular"
    "dialpad"               "fluent/dialpad_20_regular"
    "binary"                "phosphor/binary-light"
    "timestamp"             "fluent/calendar_clock_20_regular"
    "ruler"                 "fluent/ruler_20_regular"
    "ratio"                 "fluent/ratio_one_to_one_20_regular"
    "chart"                 "fluent/data_histogram_20_regular"
    "math"                  "fluent/math_symbols_20_regular"
    "color"                 "fluent/color_20_regular"
    "eyedropper"            "fluent/eyedropper_20_regular"
    "contrast"              "fluent/circle_half_fill_20_regular"
    "schedule"              "fluent/calendar_sync_20_regular"
    "file_lock"             "fluent/document_lock_20_regular"
    "subnet"                "fluent/organization_20_regular"
    "character"             "fluent/text_font_info_20_regular"
    "server"                "fluent/server_20_regular"
    "serial_port"           "fluent/serial_port_20_regular"
    "file_type"             "fluent/document_question_mark_20_regular"
    "abc"                   "fluent/text_case_uppercase_20_regular"
    "project"               "fluent/code_block_20_regular"
    "server_link"           "fluent/server_link_20_regular"
    "console"               "fluent/window_console_20_regular"
    // Plugins: system
    "folder_open"           "fluent/folder_open_20_regular"
    "history"               "fluent/history_20_regular"
    "gamepad"               "fluent/games_20_regular"
    "speaker"               "fluent/speaker_2_20_regular"
    "microphone"            "fluent/mic_20_regular"
    "brightness"            "fluent/brightness_high_20_regular"
    "coffee"                "fluent/drink_coffee_20_regular"
    "layers"                "fluent/layer_20_regular"
    "battery"               "fluent/battery_charge_20_regular"
    "gauge"                 "fluent/gauge_20_regular"
    "drive"                 "fluent/hard_drive_20_regular"
    "chip"                  "fluent/developer_board_20_regular"
    "variable"              "fluent/braces_variable_20_regular"
    "keyboard"              "fluent/keyboard_20_regular"
    // Plugins: web and network
    "web_search"            "fluent/globe_search_20_regular"
    "bookmark"              "fluent/bookmark_multiple_20_regular"
    "broom"                 "fluent/broom_20_regular"
    "weather"               "fluent/weather_partly_cloudy_day_20_regular"
    "dictionary"            "fluent/book_letter_20_regular"
    "network"               "fluent/globe_location_20_regular"
    "plug"                  "fluent/plug_connected_20_regular"
    "wifi"                  "fluent/wifi_lock_20_regular"
    "dns"                   "fluent/book_globe_20_regular"
    "pulse"                 "fluent/pulse_20_regular"
    "download"              "fluent/clock_arrow_download_20_regular"
};

thread_local! {
    /// Every symbol shown since the launcher opened, so its file is read only once.
    static LOADED: RefCell<HashMap<&'static str, Image>> = RefCell::default();
}

/// Creates the launcher window, with its symbols connected.
pub fn create_window() -> Result<AppWindow, PlatformError> {
    let win = AppWindow::new()?;
    win.global::<Symbols>().on_find(|name| symbol(&name));
    Ok(win)
}

/// Gives the memory of the loaded symbols back while the launcher is hidden.
pub fn release_symbols() {
    LOADED.with_borrow_mut(HashMap::clear);
}

fn symbol(name: &str) -> Image {
    let Some(symbol) = SYMBOLS.iter().find(|symbol| symbol.name == name) else {
        debug_assert!(false, "there is no symbol called {name:?}");
        return Image::default();
    };
    LOADED.with_borrow_mut(|loaded| {
        loaded
            .entry(symbol.name)
            .or_insert_with(|| Image::load_from_svg_data(symbol.svg).unwrap_or_default())
            .clone()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_symbol_has_its_own_name_and_can_be_drawn() {
        let mut names = HashSet::new();
        for symbol in SYMBOLS {
            assert!(names.insert(symbol.name), "{} is there twice", symbol.name);
            let image = Image::load_from_svg_data(symbol.svg).expect(symbol.name);
            let size = image.size();
            assert!(
                size.width > 0 && size.width == size.height,
                "{}",
                symbol.name
            );
        }
    }

    #[test]
    fn every_plugin_has_a_symbol_of_its_own() {
        let names: HashSet<_> = SYMBOLS.iter().map(|symbol| symbol.name).collect();
        let mut taken = HashSet::new();
        for plugin in crate::plugins::PLUGINS {
            assert!(
                names.contains(plugin.icon),
                "{}: {}",
                plugin.id,
                plugin.icon
            );
            assert!(taken.insert(plugin.icon), "{} is used twice", plugin.icon);
        }
    }
}
