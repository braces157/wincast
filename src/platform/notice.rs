//! Windows notifications that need no installed shortcut.

use std::time::Duration;

use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{
    NotificationSetting, ToastNotification, ToastNotificationManager,
};
use windows::Win32::Foundation::HINSTANCE;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_TIP, NIIF_NOSOUND, NIIF_USER, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE, IDI_APPLICATION, LoadIconW, WINDOW_EX_STYLE,
    WINDOW_STYLE,
};
use windows::core::{HSTRING, PCWSTR, h, w};

use crate::core::storage::Storage;

/// Windows removes the notification together with its icon, so the icon stays this long.
const VISIBLE_FOR: Duration = Duration::from_secs(12);
const ICON_ID: u32 = 1;
const APP_ICON: u16 = 1;

/// Shows a notification with a sound. Its thread and tray icon last only as long as it does.
pub fn show(title: &str, body: &str) {
    on_own_thread(title, body, present);
}

/// Shows an alarm that stays until it is dismissed, also in Do Not Disturb, which hides every
/// other notification.
pub fn alarm(title: &str, body: &str) {
    on_own_thread(title, body, |title, body| {
        if show_alarm(title, body).is_err() {
            present(title, body);
        }
    });
}

fn on_own_thread(title: &str, body: &str, show: fn(&str, &str)) {
    let (title, body) = (title.to_owned(), body.to_owned());
    let _ = std::thread::Builder::new()
        .name("wincast-notice".into())
        .stack_size(256 * 1024)
        .spawn(move || show(&title, &body));
}

fn show_alarm(title: &str, body: &str) -> anyhow::Result<()> {
    register_app()?;
    let content = XmlDocument::new()?;
    content.LoadXml(h!(r#"<toast scenario="alarm">
            <visual><binding template="ToastGeneric"><text/><text/></binding></visual>
            <audio src="ms-winsoundevent:Notification.Looping.Alarm" loop="false"/>
            <actions><action activationType="system" arguments="dismiss" content=""/></actions>
        </toast>"#))?;
    let lines = content.GetElementsByTagName(h!("text"))?;
    for (index, text) in (0..).zip([title, body]) {
        lines.Item(index)?.SetInnerText(&HSTRING::from(text))?;
    }
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(h!("Wincast"))?;
    // Asking fails until the first alarm, because Windows has no setting for this app yet.
    let turned_off = notifier
        .Setting()
        .is_ok_and(|setting| setting != NotificationSetting::Enabled);
    anyhow::ensure!(!turned_off, "Notifications are turned off in Windows");
    notifier.Show(&ToastNotification::CreateToastNotification(&content)?)?;
    Ok(())
}

/// Windows shows alarms only for apps it knows by name. This is how an app without an installer
/// introduces itself.
fn register_app() -> anyhow::Result<()> {
    let icon = Storage::data_dir().join("alarm.png");
    if !icon.exists() {
        let _ = std::fs::write(
            &icon,
            include_bytes!("../../assets/brand/masters/png/wincast-app-icon.png"),
        );
    }
    for (name, value) in [
        (w!("DisplayName"), HSTRING::from("Wincast")),
        (w!("IconUri"), HSTRING::from(icon.as_path())),
    ] {
        // SAFETY: The size covers the text and the zero that ends every HSTRING.
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                w!(r"Software\Classes\AppUserModelId\Wincast"),
                name,
                REG_SZ.0,
                Some(value.as_ptr().cast()),
                (value.len() as u32 + 1) * 2,
            )
        }
        .ok()?;
    }
    Ok(())
}

fn present(title: &str, body: &str) {
    // The system sound also plays in Do Not Disturb, where the notification itself is hidden.
    let _ = unsafe {
        windows::Win32::System::Diagnostics::Debug::MessageBeep(
            windows::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK,
        )
    };
    let module = unsafe { GetModuleHandleW(None) }.map(HINSTANCE::from).ok();
    // SAFETY: STATIC is a system class, and the window is destroyed below on this same thread.
    let Ok(owner) = (unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("Wincast notice"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            module,
            None,
        )
    }) else {
        return;
    };
    let icon = unsafe { LoadIconW(module, PCWSTR(APP_ICON as usize as *const u16)) }
        .or_else(|_| unsafe { LoadIconW(None, IDI_APPLICATION) })
        .unwrap_or_default();
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: owner,
        uID: ICON_ID,
        uFlags: NIF_ICON | NIF_TIP | NIF_INFO,
        hIcon: icon,
        hBalloonIcon: icon,
        dwInfoFlags: NIIF_USER | NIIF_NOSOUND,
        ..Default::default()
    };
    copy_text("Wincast", &mut data.szTip);
    copy_text(title, &mut data.szInfoTitle);
    copy_text(body, &mut data.szInfo);
    // SAFETY: `data` is initialized, names a live window and carries its own size.
    unsafe {
        if Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            std::thread::sleep(VISIBLE_FOR);
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
        let _ = DestroyWindow(owner);
    }
}

/// Copies as much as fits, leaving the terminating zero in place.
fn copy_text(text: &str, buffer: &mut [u16]) {
    let room = buffer.len() - 1;
    let mut used = 0;
    for character in text.chars() {
        let mut units = [0; 2];
        let units = character.encode_utf16(&mut units);
        if used + units.len() > room {
            break;
        }
        buffer[used..used + units.len()].copy_from_slice(units);
        used += units.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "shows an alarm on the screen"]
    fn windows_accepts_an_alarm() {
        show_alarm("Test of <Wincast> & alarms", "Time is up").unwrap();
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        let mut buffer = [0u16; 6];
        copy_text("ab😀😀😀", &mut buffer);
        assert_eq!(String::from_utf16_lossy(&buffer[..4]), "ab😀");
        assert_eq!(buffer[4..], [0, 0]);
    }
}
