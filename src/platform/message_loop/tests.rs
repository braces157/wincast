use super::bindings::replace_hotkey;
use super::clipboard::{
    ClipboardFormatChoice, ClipboardMonitor, MonitorMode, choose_clipboard_format, identify_source,
    query_process_path,
};
use super::clipboard_decode::{
    decode_dropfiles_clipboard, decode_utf16_clipboard_text, parse_dropfiles_payload,
};
use super::hotkeys::{
    HookAction, LowLevelHotkeyState, SharedHotkeyDedup, WIN_START_MASK_SCAN, WIN_START_MASK_VK,
    build_start_menu_mask_inputs, event_for_fallback_hotkey, event_for_native_hotkey,
    fallback_modifiers_match, is_trackable_vk, should_watchdog_reinstall,
};
use super::image_encoder::{
    ClipboardImageJob, ImageEncodeQueue, ImageEncoder, complete_image, image_job_is_current,
};
use super::instance::{LauncherMessages, dispatch_trigger, should_accept_external_message};
use super::{
    Commands, DEFAULT_TOGGLE_HOTKEY_ID, LoopCommand, PlatformEvent, WIN_TAP_HOTKEY_ID,
    WINCAST_INJECTED_TAG,
};
use crate::platform::icons::dib_to_png;
use std::cell::Cell;
use std::collections::HashSet;
use std::ffi::{OsString, c_void};
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, HWND};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOD_ALT,
    MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_RWIN, VK_SPACE,
};
use windows::Win32::UI::Shell::DROPFILES;
use windows::Win32::UI::WindowsAndMessaging::{
    LLKHF_ALTDOWN, LLKHF_INJECTED, RegisterWindowMessageW, WM_HOTKEY,
};
use windows::core::{HRESULT, w};

#[test]
fn launcher_messages_distinguish_show_and_toggle() {
    let messages = LauncherMessages::register();
    let show = unsafe { RegisterWindowMessageW(w!("Wincast_Show")) };
    let toggle = unsafe { RegisterWindowMessageW(w!("Wincast_Toggle")) };
    assert!(matches!(
        messages.event(show),
        Some(PlatformEvent::ShowLauncher)
    ));
    assert!(matches!(
        messages.event(toggle),
        Some(PlatformEvent::ToggleLauncher)
    ));
    assert!(messages.event(WM_HOTKEY).is_none());
    assert!(LauncherMessages { show: 0, toggle: 0 }.event(0).is_none());
}

#[test]
fn fallback_hotkey_uses_tracked_left_right_modifiers() {
    let held = HashSet::from([u32::from(VK_LCONTROL.0), u32::from(VK_LMENU.0)]);
    assert!(fallback_modifiers_match(
        MOD_ALT.0 | MOD_CONTROL.0,
        LLKHF_ALTDOWN.0,
        &held,
    ));
    assert!(!fallback_modifiers_match(MOD_ALT.0, LLKHF_ALTDOWN.0, &held));
    assert!(!fallback_modifiers_match(
        MOD_ALT.0 | MOD_SHIFT.0,
        LLKHF_ALTDOWN.0,
        &held,
    ));
    let win_held = HashSet::from([u32::from(VK_LWIN.0), u32::from(VK_LSHIFT.0)]);
    assert!(fallback_modifiers_match(
        MOD_WIN.0 | MOD_SHIFT.0,
        0,
        &win_held,
    ));
    assert!(!fallback_modifiers_match(MOD_SHIFT.0, 0, &win_held));
}

#[test]
fn win_tap_passes_chords_and_only_fires_on_uninterrupted_release() {
    let hwnd = HWND(1234 as *mut c_void);
    let mut state = LowLevelHotkeyState {
        hwnd,
        ..Default::default()
    };
    let t0 = Instant::now();
    let lwin = u32::from(VK_LWIN.0);
    let rwin = u32::from(VK_RWIN.0);
    let key_h = u32::from(b'H');

    assert_eq!(
        state.process_key_event(lwin, 0, 0, true, t0, |_| false),
        HookAction::Pass
    );
    assert!(state.held_vks.contains(&lwin));
    assert_eq!(
        state.process_key_event(lwin, 0, 0, false, t0 + Duration::from_millis(80), |_| false),
        HookAction::BareWinTap {
            hwnd,
            vk: lwin,
            should_deliver: true,
        }
    );
    assert!(!state.held_vks.contains(&lwin));

    // Sub-25ms contact bounce suppresses duplicate delivery while still masking Start menu...
    state.record(WIN_TAP_HOTKEY_ID, t0 + Duration::from_millis(80));
    assert_eq!(
        state.process_key_event(rwin, 0, 0, true, t0 + Duration::from_millis(90), |_| false),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(rwin, 0, 0, false, t0 + Duration::from_millis(100), |_| {
            false
        }),
        HookAction::BareWinTap {
            hwnd,
            vk: rwin,
            should_deliver: false,
        }
    );

    // ...while a fast intentional Win -> Win double-tap (70ms later) delivers so the
    // second tap cleanly closes the launcher instead of being eaten by the 120ms WM_HOTKEY dedup.
    assert_eq!(
        state.process_key_event(lwin, 0, 0, true, t0 + Duration::from_millis(125), |_| false),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(lwin, 0, 0, false, t0 + Duration::from_millis(150), |_| {
            false
        }),
        HookAction::BareWinTap {
            hwnd,
            vk: lwin,
            should_deliver: true,
        }
    );

    let t1 = t0 + Duration::from_secs(1);
    assert_eq!(
        state.process_key_event(lwin, 0, 0, true, t1, |_| false),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(key_h, 0, 0, true, t1, |_| true),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(key_h, 0, 0, false, t1, |_| true),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(lwin, 0, 0, false, t1, |_| false),
        HookAction::Pass
    );
}

#[test]
fn win_tap_handles_injected_events_and_stale_held_keys() {
    let hwnd = HWND(5678 as *mut c_void);
    let mut state = LowLevelHotkeyState {
        hwnd,
        ..Default::default()
    };
    let t0 = Instant::now();
    let lwin = u32::from(VK_LWIN.0);
    let lctrl = u32::from(VK_LCONTROL.0);

    assert_eq!(
        state.process_key_event(lwin, 0, 0, true, t0, |_| false),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(
            u32::from(WIN_START_MASK_VK),
            LLKHF_INJECTED.0,
            WINCAST_INJECTED_TAG,
            true,
            t0,
            |_| false
        ),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(lwin, 0, 0, false, t0 + Duration::from_millis(50), |_| false),
        HookAction::BareWinTap {
            hwnd,
            vk: lwin,
            should_deliver: true,
        }
    );

    let t1 = t0 + Duration::from_secs(1);
    assert_eq!(
        state.process_key_event(lwin, 0, 0, true, t1, |_| false),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(0xE8, LLKHF_INJECTED.0, 0x4D57_4D4B, true, t1, |_| false),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(lwin, 0, 0, false, t1, |_| false),
        HookAction::Pass
    );

    let t2 = t0 + Duration::from_secs(2);
    assert_eq!(
        state.process_key_event(lwin, 0, 0, true, t2, |_| false),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(lwin, LLKHF_INJECTED.0, 0x4D57_5755, false, t2, |_| false),
        HookAction::Pass
    );
    assert!(!state.held_vks.contains(&lwin));
    assert!(state.win_tap.is_idle());

    let rwin = u32::from(VK_RWIN.0);
    let t2b = t0 + Duration::from_millis(2500);
    assert_eq!(
        state.process_key_event(lwin, 0, 0, true, t2b, |_| false),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(rwin, LLKHF_INJECTED.0, 0x1234, false, t2b, |_| false),
        HookAction::Pass
    );
    // Injected other-Win up mid-hold suppresses toggling while still masking Start menu.
    assert_eq!(
        state.process_key_event(lwin, 0, 0, false, t2b, |_| false),
        HookAction::BareWinTap {
            hwnd,
            vk: lwin,
            should_deliver: false,
        }
    );

    let alt = u32::from(VK_LMENU.0);
    let space = u32::from(VK_SPACE.0);
    state.bindings.insert(
        DEFAULT_TOGGLE_HOTKEY_ID,
        ((MOD_ALT | MOD_NOREPEAT).0, space),
    );
    let t2c = t0 + Duration::from_millis(2800);
    assert_eq!(
        state.process_key_event(alt, LLKHF_INJECTED.0, 0, true, t2c, |_| false),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(
            space,
            LLKHF_INJECTED.0 | LLKHF_ALTDOWN.0,
            0,
            true,
            t2c,
            |_| false
        ),
        HookAction::PostFallbacks {
            hwnd,
            ids: vec![DEFAULT_TOGGLE_HOTKEY_ID],
        }
    );
    assert_eq!(
        state.process_key_event(space, LLKHF_INJECTED.0, 0, false, t2c, |_| false),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(alt, LLKHF_INJECTED.0, 0, false, t2c, |_| false),
        HookAction::Pass
    );
    assert!(state.held_vks.is_empty());
    assert!(state.win_tap.is_idle());
    assert_eq!(
        state.process_key_event(lwin, LLKHF_INJECTED.0, 0, true, t2c, |_| false),
        HookAction::Pass
    );
    assert!(state.win_tap.is_idle());
    assert_eq!(
        state.process_key_event(lwin, LLKHF_INJECTED.0, 0, false, t2c, |_| false),
        HookAction::Pass
    );
    state.bindings.clear();

    // Held modifier at Win-down suppresses toggle while still masking Start menu on Win-up.
    let t3 = t0 + Duration::from_secs(3);
    state.held_vks.insert(lctrl);
    assert_eq!(
        state.process_key_event(lwin, 0, 0, true, t3, |vk| vk == lctrl),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(lwin, 0, 0, false, t3, |vk| vk == lctrl),
        HookAction::BareWinTap {
            hwnd,
            vk: lwin,
            should_deliver: false,
        }
    );
    assert!(state.held_vks.contains(&lctrl));

    let t4 = t0 + Duration::from_secs(4);
    assert_eq!(
        state.process_key_event(lwin, 0, 0, true, t4, |_| false),
        HookAction::Pass
    );
    assert!(!state.held_vks.contains(&lctrl));
    assert_eq!(
        state.process_key_event(lwin, 0, 0, false, t4, |_| false),
        HookAction::BareWinTap {
            hwnd,
            vk: lwin,
            should_deliver: true,
        }
    );

    // Typing rollover (Space DOWN -> LWin DOWN -> Space UP -> LWin UP) must mask Start menu
    // without toggling Wincast, because releasing Space does not disarm Windows' Start menu.
    let t5 = t0 + Duration::from_secs(5);
    let space = u32::from(VK_SPACE.0);
    assert_eq!(
        state.process_key_event(space, 0, 0, true, t5, |_| false),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(lwin, 0, 0, true, t5 + Duration::from_millis(5), |vk| vk == space),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(space, 0, 0, false, t5 + Duration::from_millis(10), |_| false),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(lwin, 0, 0, false, t5 + Duration::from_millis(20), |_| false),
        HookAction::BareWinTap {
            hwnd,
            vk: lwin,
            should_deliver: false,
        }
    );

    // Fast double-tap race: if Tap 1's synthetic WINCAST_INJECTED_TAG Win-up arrives after
    // Tap 2's physical Win-down, swallow it so win32k never sees an unmasked Win release.
    let t6 = t0 + Duration::from_secs(6);
    assert_eq!(
        state.process_key_event(lwin, 0, 0, true, t6, |_| false),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(
            lwin,
            LLKHF_INJECTED.0,
            WINCAST_INJECTED_TAG,
            false,
            t6 + Duration::from_millis(2),
            |_| false,
        ),
        HookAction::SwallowStaleSyntheticWinUp
    );
    assert_eq!(
        state.process_key_event(lwin, 0, 0, false, t6 + Duration::from_millis(25), |_| false),
        HookAction::BareWinTap {
            hwnd,
            vk: lwin,
            should_deliver: true,
        }
    );

    // Stale LWin in held_vks (e.g. missed prior Win-up) must still mask Start on next Win-up.
    let t7 = t0 + Duration::from_secs(7);
    state.held_vks.insert(lwin);
    assert_eq!(
        state.process_key_event(lwin, 0, 0, true, t7, |vk| vk == lwin),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(lwin, 0, 0, false, t7 + Duration::from_millis(20), |_| false),
        HookAction::BareWinTap {
            hwnd,
            vk: lwin,
            should_deliver: false,
        }
    );

    // Non-trackable VKs (0x00 where Windows GetAsyncKeyState(0) permanently returns -32768,
    // IME VK_PACKET 0xE7, and 0xFF) must never enter held_vks or poison later bare Win taps.
    assert!(!is_trackable_vk(0));
    assert!(!is_trackable_vk(0xE7));
    assert!(!is_trackable_vk(0xFF));
    assert!(is_trackable_vk(lwin));
    let t8 = t0 + Duration::from_secs(8);
    for bogus_vk in [0u32, 0xE7, 0xFF] {
        assert_eq!(
            state.process_key_event(bogus_vk, 0, 0, true, t8, |_| true),
            HookAction::Pass
        );
        assert!(!state.held_vks.contains(&bogus_vk));
    }
    assert_eq!(
        state.process_key_event(lwin, 0, 0, true, t8 + Duration::from_millis(10), |vk| vk == 0),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(lwin, 0, 0, false, t8 + Duration::from_millis(40), |vk| vk == 0),
        HookAction::BareWinTap {
            hwnd,
            vk: lwin,
            should_deliver: true,
        }
    );
}

#[test]
fn start_menu_mask_inputs_are_balanced_and_tagged() {
    assert_eq!(WIN_START_MASK_VK, VK_LCONTROL.0);
    assert_eq!(WIN_START_MASK_SCAN, 0x1D);
    for (vk, scan) in [(u32::from(VK_LWIN.0), 0x5B), (u32::from(VK_RWIN.0), 0x5C)] {
        let inputs = build_start_menu_mask_inputs(vk);
        assert_eq!(inputs.len(), 3);
        for input in &inputs {
            assert_eq!(input.r#type, INPUT_KEYBOARD);
            let ki = unsafe { input.Anonymous.ki };
            assert_eq!(ki.dwExtraInfo, WINCAST_INJECTED_TAG);
        }
        let ki0 = unsafe { inputs[0].Anonymous.ki };
        let ki1 = unsafe { inputs[1].Anonymous.ki };
        let ki2 = unsafe { inputs[2].Anonymous.ki };
        assert_eq!(ki0.wVk.0, WIN_START_MASK_VK);
        assert_eq!(ki0.wScan, WIN_START_MASK_SCAN);
        assert_eq!(ki0.dwFlags, KEYBD_EVENT_FLAGS(0));
        assert_eq!(ki1.wVk.0, WIN_START_MASK_VK);
        assert_eq!(ki1.wScan, WIN_START_MASK_SCAN);
        assert_eq!(ki1.dwFlags, KEYEVENTF_KEYUP);
        assert_eq!(ki2.wVk.0, vk as u16);
        assert_eq!(ki2.wScan, scan);
        assert_eq!(ki2.dwFlags, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP);
    }
}

#[test]
fn hotkey_event_mapping_distinguishes_native_and_fallback_ids() {
    assert!(matches!(
        event_for_native_hotkey(DEFAULT_TOGGLE_HOTKEY_ID),
        PlatformEvent::ToggleLauncher
    ));
    assert!(matches!(
        event_for_native_hotkey(WIN_TAP_HOTKEY_ID),
        PlatformEvent::HotkeyTriggered {
            id: WIN_TAP_HOTKEY_ID
        }
    ));
    assert!(matches!(
        event_for_fallback_hotkey(DEFAULT_TOGGLE_HOTKEY_ID),
        PlatformEvent::ToggleLauncher
    ));
    assert!(matches!(
        event_for_fallback_hotkey(WIN_TAP_HOTKEY_ID),
        PlatformEvent::ToggleLauncher
    ));
    assert!(matches!(
        event_for_fallback_hotkey(99),
        PlatformEvent::HotkeyTriggered { id: 99 }
    ));
}

#[test]
fn external_trigger_dedup_suppresses_duplicate_burst_only() {
    let base = Instant::now();
    let mut last = None;
    assert!(should_accept_external_message(&mut last, 0xC100, base));
    assert!(!should_accept_external_message(
        &mut last,
        0xC100,
        base + Duration::from_millis(20),
    ));
    assert!(should_accept_external_message(
        &mut last,
        0xC101,
        base + Duration::from_millis(25),
    ));
    assert!(should_accept_external_message(
        &mut last,
        0xC101,
        base + Duration::from_millis(90),
    ));
}

#[test]
fn choose_clipboard_format_priorities() {
    assert_eq!(
        choose_clipboard_format(true, true, true, true, true, Some("hello world")),
        Some(ClipboardFormatChoice::Files)
    );
    assert_eq!(
        choose_clipboard_format(
            false,
            true,
            true,
            true,
            true,
            Some("https://example.com/photo.png")
        ),
        Some(ClipboardFormatChoice::Png)
    );
    assert_eq!(
        choose_clipboard_format(
            false,
            true,
            true,
            false,
            false,
            Some(r"C:\Users\me\shot.png")
        ),
        Some(ClipboardFormatChoice::Png)
    );
    assert_eq!(
        choose_clipboard_format(false, true, true, false, false, Some("   \t\n ")),
        Some(ClipboardFormatChoice::Png)
    );
    assert_eq!(
        choose_clipboard_format(false, true, true, true, false, Some("Hello world")),
        Some(ClipboardFormatChoice::Text)
    );
    assert_eq!(
        choose_clipboard_format(
            false,
            true,
            true,
            false,
            false,
            Some("https://example.com\nsecond line")
        ),
        Some(ClipboardFormatChoice::Text)
    );
    assert_eq!(
        choose_clipboard_format(false, true, false, true, true, None),
        Some(ClipboardFormatChoice::Text)
    );
    assert_eq!(
        choose_clipboard_format(false, false, true, true, true, None),
        Some(ClipboardFormatChoice::Png)
    );
    assert_eq!(
        choose_clipboard_format(false, false, false, true, true, None),
        Some(ClipboardFormatChoice::DibV5)
    );
    assert_eq!(
        choose_clipboard_format(false, false, false, false, true, None),
        Some(ClipboardFormatChoice::Dib)
    );
    assert_eq!(
        choose_clipboard_format(false, false, false, false, false, None),
        None
    );
}

#[test]
fn decodes_null_terminated_utf16_and_rejects_whitespace_only() {
    let wide: Vec<u16> = "hello\0ignored".encode_utf16().collect();
    let bytes: Vec<u8> = wide.into_iter().flat_map(u16::to_le_bytes).collect();
    match decode_utf16_clipboard_text(&bytes, Some("Code".into()), 0) {
        Some(PlatformEvent::ClipboardText {
            text, source_app, ..
        }) => {
            assert_eq!(text, "hello");
            assert_eq!(source_app.as_deref(), Some("Code"));
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert!(decode_utf16_clipboard_text(&[0, 0], None, 0).is_none());

    let ws: Vec<u8> = "  \t\r\n  \0"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    assert!(decode_utf16_clipboard_text(&ws, None, 0).is_none());
}

#[test]
fn decodes_utf16_and_ansi_dropfiles_and_skips_empty() {
    let hdr_len = size_of::<DROPFILES>();
    let mut wide_raw = vec![0u8; hdr_len];
    wide_raw[0..4].copy_from_slice(&(hdr_len as u32).to_le_bytes());
    wide_raw[16..20].copy_from_slice(&1i32.to_le_bytes());
    for unit in r"C:\a.txt"
        .encode_utf16()
        .chain([0])
        .chain(r"D:\b\c.png".encode_utf16())
        .chain([0, 0])
    {
        wide_raw.extend_from_slice(&unit.to_le_bytes());
    }
    match decode_dropfiles_clipboard(&wide_raw, Some("explorer".into()), 0) {
        Some(PlatformEvent::ClipboardFiles {
            hash,
            paths,
            source_app,
            ..
        }) => {
            assert!(!hash.is_empty());
            assert_eq!(
                paths,
                vec![PathBuf::from(r"C:\a.txt"), PathBuf::from(r"D:\b\c.png")]
            );
            assert_eq!(source_app.as_deref(), Some("explorer"));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let mut ansi_raw = vec![0u8; hdr_len];
    ansi_raw[0..4].copy_from_slice(&(hdr_len as u32).to_le_bytes());
    ansi_raw.extend_from_slice(b"C:\\one.txt\0\0");
    assert_eq!(
        parse_dropfiles_payload(&ansi_raw),
        vec![PathBuf::from(r"C:\one.txt")]
    );

    let mut empty_raw = vec![0u8; hdr_len];
    empty_raw[0..4].copy_from_slice(&(hdr_len as u32).to_le_bytes());
    empty_raw[16..20].copy_from_slice(&1i32.to_le_bytes());
    empty_raw.extend_from_slice(&[0, 0]);
    assert!(decode_dropfiles_clipboard(&empty_raw, None, 0).is_none());
}

#[test]
fn cf_dib_conversion_from_bitmapinfoheader() {
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: 1,
        biHeight: 1,
        biPlanes: 1,
        biBitCount: 24,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let mut dib = unsafe {
        std::slice::from_raw_parts(
            (&header as *const BITMAPINFOHEADER).cast::<u8>(),
            size_of::<BITMAPINFOHEADER>(),
        )
    }
    .to_vec();
    dib.extend_from_slice(&[10, 20, 30, 0]);
    let (png_bytes, w, h) = dib_to_png(&dib).unwrap();
    assert_eq!((w, h), (1, 1));
    assert!(png_bytes.starts_with(b"\x89PNG"));
}

#[test]
fn win_tap_repeat_and_dual_win() {
    let (l, r) = (u32::from(VK_LWIN.0), u32::from(VK_RWIN.0));
    let now = Instant::now();
    // Single Win with key-repeat toggles once and masks Start once.
    {
        let mut state = LowLevelHotkeyState::default();
        let mut toggles = 0;
        let mut masks = 0;
        for (vk, down) in [(l, true), (l, true), (l, false)] {
            match state.process_key_event(vk, 0, 0, down, now, |_| true) {
                HookAction::Pass => {}
                HookAction::BareWinTap { should_deliver, .. } if !down => {
                    masks += 1;
                    if should_deliver {
                        toggles += 1;
                    }
                }
                other => panic!("unexpected action {other:?}"),
            }
        }
        assert_eq!((toggles, masks), (1, 1));
    }

    // Simultaneous LWin+RWin (even if GetAsyncKeyState lags and returns false on the second press)
    // must mask Start on BOTH releases and toggle Wincast 0 times.
    for keys in [
        [(l, true), (r, true), (l, false), (r, false)],
        [(l, true), (r, true), (r, false), (l, false)],
    ] {
        for async_lag in [false, true] {
            let mut state = LowLevelHotkeyState::default();
            let mut toggles = 0;
            let mut masks = 0;
            for (idx, (vk, down)) in keys.into_iter().enumerate() {
                let ts = now + Duration::from_millis(idx as u64 * 2);
                match state.process_key_event(vk, 0, 0, down, ts, |_| !async_lag) {
                    HookAction::Pass => {}
                    HookAction::BareWinTap { should_deliver, .. } if !down => {
                        masks += 1;
                        if should_deliver {
                            toggles += 1;
                        }
                    }
                    other => panic!("unexpected action {other:?}"),
                }
            }
            assert_eq!(
                (toggles, masks),
                (0, 2),
                "dual-win with async_lag={async_lag} must mask both releases without toggling"
            );
            assert!(state.win_tap.is_idle());
        }
    }
}

#[test]
fn hook_watchdog_reinstalls_only_when_missing_or_silently_evicted_while_idle() {
    // Missing hook always triggers retry regardless of state or cooldown.
    assert!(should_watchdog_reinstall(true, false, 10_000, 10_000, 10_000, None));

    // Active hook (seen event recently) never reinstalls.
    assert!(!should_watchdog_reinstall(
        false,
        true,
        50_000,
        47_000,
        0,
        Some(1_000),
    ));

    // Silent hook while user is AFK never reinstalls.
    assert!(!should_watchdog_reinstall(
        false,
        true,
        50_000,
        10_000,
        0,
        Some(6_000),
    ));

    // Silent hook while keys are held never interrupts mid-gesture.
    assert!(!should_watchdog_reinstall(
        false,
        false,
        50_000,
        10_000,
        0,
        Some(1_000),
    ));

    // Silent hook during cooldown never thrashes.
    assert!(!should_watchdog_reinstall(
        false,
        true,
        50_000,
        10_000,
        45_000,
        Some(1_000),
    ));

    // Silent hook + active user + idle gesture + past cooldown => self-heal reinstall.
    assert!(should_watchdog_reinstall(
        false,
        true,
        50_000,
        10_000,
        10_000,
        Some(1_000),
    ));
}

#[test]
fn native_fallback_dedup_boundary() {
    let mut state = LowLevelHotkeyState::default();
    state.bindings.insert(9, (0, 65));
    state.bindings.insert(11, (0, 66));
    let now = Instant::now();

    // The shared table enforces the 120ms boundary directly.
    let dedup = SharedHotkeyDedup::default();
    assert!(!dedup.recent(7, now));
    dedup.record(7, now);
    assert!(dedup.recent(7, now + Duration::from_millis(119)));
    assert!(!dedup.recent(7, now + Duration::from_millis(120)));

    // Fallback delivery on the hook thread records into the shared table...
    assert!(matches!(
        state.match_fallback_hotkeys(65, 0, now),
        HookAction::PostFallbacks { .. }
    ));
    // ...so the native WM_HOTKEY path on the Win32 loop thread sees the same window.
    let shared = Arc::clone(&state.dedup);
    assert!(!shared.accept_native(9, now + Duration::from_millis(119)));
    assert!(shared.accept_native(10, now + Duration::from_millis(119)));
    assert!(shared.accept_native(9, now + Duration::from_millis(120)));

    // Conversely, a native hotkey accepted in the shared table suppresses the
    // low-level fallback for the same id inside the window, and not after it.
    assert!(shared.accept_native(11, now + Duration::from_millis(200)));
    assert_eq!(
        state.match_fallback_hotkeys(66, 0, now + Duration::from_millis(250)),
        HookAction::Pass
    );
    assert_eq!(
        state.process_key_event(66, 0, 0, false, now + Duration::from_millis(251), |_| false),
        HookAction::Pass
    );
    assert!(matches!(
        state.match_fallback_hotkeys(66, 0, now + Duration::from_millis(320)),
        HookAction::PostFallbacks { ids, .. } if ids == vec![11]
    ));
}

#[test]
fn hotkey_replace_rollback_matrix() {
    let old = (1, 65);
    let new = (2, 66);
    assert_eq!(
        replace_hotkey(Some(old), old, || panic!(), |_| panic!()),
        Some(old)
    );
    for restored in [true, false] {
        let mut removed = 0;
        let mut attempts = Vec::new();
        let active = replace_hotkey(
            Some(old),
            new,
            || removed += 1,
            |binding| {
                attempts.push(binding);
                binding == old && restored
            },
        );
        assert_eq!(removed, 1);
        assert_eq!(attempts, [new, old]);
        assert_eq!(active, restored.then_some(old));
    }
}

#[test]
fn clipboard_retry_and_pause() {
    let mut monitor = ClipboardMonitor {
        mode: MonitorMode::Idle,
        last_seq: 0,
    };
    assert!(monitor.retry());
    assert!(monitor.retry());
    assert!(!monitor.retry());
    monitor.success(42);
    assert_eq!(monitor.mode, MonitorMode::Idle);
    assert!(!monitor.should_read(42));
    assert!(monitor.should_read(43));
    monitor.success(0);
    assert!(monitor.should_read(0));
    monitor.mode = MonitorMode::Paused;
    assert!(!monitor.retry());
    assert!(!monitor.should_read(0));
    assert!(!monitor.should_read(43));
}

fn idle_encoder() -> ImageEncoder {
    ImageEncoder {
        queue: Arc::new((Mutex::new(ImageEncodeQueue::default()), Condvar::new())),
        join: None,
    }
}

fn png_job() -> ClipboardImageJob {
    ClipboardImageJob::Png {
        bytes: vec![],
        source_app: None,
        capture_epoch: 0,
    }
}

#[test]
fn image_queue_generation() {
    let mut encoder = idle_encoder();
    encoder.queue.0.lock().unwrap().next_seq = u32::MAX - 1;
    encoder.submit(png_job());
    assert!(image_job_is_current(&encoder.queue, u32::MAX));
    encoder.submit(png_job());
    assert!(!image_job_is_current(&encoder.queue, u32::MAX));
    assert!(image_job_is_current(&encoder.queue, 1));
    assert_eq!(
        encoder.queue.0.lock().unwrap().pending.as_ref().unwrap().0,
        1
    );
    encoder.shutdown();
    assert!(!image_job_is_current(&encoder.queue, 1));
    assert!(encoder.queue.0.lock().unwrap().pending.is_none());
}

fn wide_dropfiles(units: impl IntoIterator<Item = u16>) -> Vec<u8> {
    let len = size_of::<DROPFILES>();
    let mut raw = vec![0; len];
    raw[..4].copy_from_slice(&(len as u32).to_le_bytes());
    raw[16..20].copy_from_slice(&1i32.to_le_bytes());
    raw.extend(units.into_iter().flat_map(u16::to_le_bytes));
    raw
}

#[test]
fn dropfiles_malformed_boundaries() {
    let path = r"C:\folder\🚀.txt";
    let mut raw = wide_dropfiles(path.encode_utf16());
    assert!(parse_dropfiles_payload(&raw[..19]).is_empty());
    assert_eq!(parse_dropfiles_payload(&raw), [PathBuf::from(path)]);
    raw.push(0xff);
    assert_eq!(parse_dropfiles_payload(&raw), [PathBuf::from(path)]);
    let mut raw = wide_dropfiles(path.encode_utf16().chain([0, 0, 65, 0]));
    assert_eq!(parse_dropfiles_payload(&raw), [PathBuf::from(path)]);
    for offset in [0, 19, raw.len() as u32, u32::MAX] {
        raw[..4].copy_from_slice(&offset.to_le_bytes());
        assert!(parse_dropfiles_payload(&raw).is_empty());
    }
}

#[test]
fn synchronous_callback_can_reenter_trigger_filter() {
    let last = Cell::new(None);
    let now = Instant::now();
    let nested = Cell::new(false);
    dispatch_trigger(&last, 1, now, || {
        dispatch_trigger(&last, 1, now, || panic!("duplicate"));
        dispatch_trigger(&last, 2, now, || nested.set(true));
    });
    assert!(nested.get());
}

#[test]
fn shutdown_bypasses_poisoned_or_locked_queue() {
    let commands = Commands::default();
    let _ = std::panic::catch_unwind(|| {
        let _held = commands.pending.lock().unwrap();
        panic!("poison command queue");
    });
    commands.push(LoopCommand::SetClipboardPaused(true));
    assert_eq!(commands.take().len(), 1);
    let _held = commands.pending.lock().unwrap_err().into_inner();
    commands.push(LoopCommand::Shutdown);
    assert!(commands.stopped.load(Ordering::Acquire));
}

#[test]
fn inaccessible_owner_never_uses_foreground() {
    let hwnd = HWND(std::ptr::dangling_mut());
    assert!(identify_source(Err(HRESULT::from_win32(5)), || panic!(), |_| panic!()).is_none());
    assert_eq!(identify_source(Ok(hwnd), || panic!(), |_| None), None);
    assert_eq!(
        identify_source(Err(HRESULT(0)), || hwnd, |_| Some("editor".into())).as_deref(),
        Some("editor")
    );
    assert!(identify_source(Err(HRESULT(0)), HWND::default, |_| panic!()).is_none());
}

#[test]
fn process_path_retries_only_insufficient_buffer() {
    let long = "a".repeat(2500);
    let mut sizes = Vec::new();
    let path = query_process_path(|buf| {
        sizes.push(buf.len());
        if buf.len() <= long.len() {
            return Err(HRESULT::from_win32(ERROR_INSUFFICIENT_BUFFER.0));
        }
        buf[..long.len()].fill(97);
        Ok(long.len())
    });
    assert_eq!(sizes, [1024, 2048, 4096]);
    assert_eq!(path, Some(long));
    assert!(
        query_process_path(|buf| {
            assert_eq!(buf.len(), 1024);
            Err(HRESULT::from_win32(5))
        })
        .is_none()
    );
}

#[test]
fn pause_discards_pending_in_flight_and_completed_images() {
    let encoder = idle_encoder();
    encoder.submit(png_job());
    encoder.cancel();
    assert!(encoder.queue.0.lock().unwrap().pending.is_none());
    assert!(!complete_image(&encoder.queue, 1, PlatformEvent::TrayOpen));
    encoder.submit(png_job());
    assert!(complete_image(&encoder.queue, 2, PlatformEvent::TrayOpen));
    encoder.cancel();
    assert!(encoder.take_completed().is_none());
    encoder.submit(png_job());
    assert!(!complete_image(&encoder.queue, 1, PlatformEvent::TrayOpen));
    assert!(complete_image(&encoder.queue, 3, PlatformEvent::TrayOpen));
    assert!(encoder.take_completed().is_some());
}

#[test]
fn dropfiles_preserves_unpaired_surrogates() {
    let units = [67, 58, 92, 0xd800, 46, 97];
    let raw = wide_dropfiles(units.into_iter().chain([0, 0]));
    assert_eq!(
        parse_dropfiles_payload(&raw),
        [PathBuf::from(OsString::from_wide(&units))]
    );
}

#[test]
fn dropfiles_hash_cannot_collide_with_plain_text() {
    let path = r"C:\folder\file.txt";
    let raw_files = wide_dropfiles(path.encode_utf16().chain([0, 0]));
    let raw_text: Vec<u8> = format!("files:\n{}", path.to_lowercase())
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    let Some(PlatformEvent::ClipboardFiles {
        hash: files_hash, ..
    }) = decode_dropfiles_clipboard(&raw_files, None, 7)
    else {
        panic!("expected files event");
    };
    let Some(PlatformEvent::ClipboardText {
        hash: text_hash, ..
    }) = decode_utf16_clipboard_text(&raw_text, None, 7)
    else {
        panic!("expected text event");
    };
    assert_ne!(files_hash, text_hash);
}
