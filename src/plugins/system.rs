//! Volume, brightness, disks, system facts, environment variables and window tricks.

use std::path::Path;

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::{COLORREF, GENERIC_READ, GENERIC_WRITE, HANDLE, HWND};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    EDataFlow, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eCommunications, eConsole,
    eRender,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW,
    GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW, OPEN_EXISTING,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::Win32::System::SystemInformation::{
    GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, HWND_NOTOPMOST, HWND_TOPMOST, IsWindow, LWA_ALPHA,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetLayeredWindowAttributes, SetWindowLongPtrW,
    SetWindowPos, WS_EX_LAYERED, WS_EX_TOPMOST,
};
use windows::core::{HSTRING, PCWSTR, w};

use super::datetime::{duration_text, format_local};
use super::provider::words_match;
use super::{Ask, Row, Run};
use crate::core::now_epoch_secs;
use crate::core::types::ExecOutcome;

const GB: f64 = 1024.0 * 1024.0 * 1024.0;

// ---- Volume ----

/// Keeps COM alive on this thread for as long as a COM object is used.
pub(super) struct Com(bool);

impl Com {
    pub(super) fn enter() -> Self {
        // SAFETY: Balanced by `drop`. A thread that already chose another model keeps it.
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Pairs with the successful CoInitializeEx in `enter`.
            unsafe { CoUninitialize() };
        }
    }
}

fn with_endpoint<T>(
    flow: EDataFlow,
    use_endpoint: impl FnOnce(&IAudioEndpointVolume) -> windows::core::Result<T>,
) -> Result<T> {
    let _com = Com::enter();
    // SAFETY: COM is initialized for this scope and every interface is released before it ends.
    unsafe {
        let devices: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
        let role = if flow == eCapture {
            eCommunications
        } else {
            eConsole
        };
        let device = devices
            .GetDefaultAudioEndpoint(flow, role)
            .map_err(|_| anyhow!("No audio device is connected"))?;
        let endpoint: IAudioEndpointVolume = device.Activate(CLSCTX_INPROC_SERVER, None)?;
        Ok(use_endpoint(&endpoint)?)
    }
}

fn read_level(flow: EDataFlow) -> Result<(u32, bool)> {
    with_endpoint(flow, |endpoint| unsafe {
        let level = endpoint.GetMasterVolumeLevelScalar()?;
        Ok((
            (level * 100.0).round() as u32,
            endpoint.GetMute()?.as_bool(),
        ))
    })
}

fn set_level(flow: EDataFlow, percent: u32) -> Result<()> {
    with_endpoint(flow, |endpoint| unsafe {
        endpoint.SetMasterVolumeLevelScalar(percent.min(100) as f32 / 100.0, std::ptr::null())?;
        endpoint.SetMute(percent == 0, std::ptr::null())
    })
}

/// Flips mute and returns the new state.
fn toggle_mute(flow: EDataFlow) -> Result<bool> {
    with_endpoint(flow, |endpoint| unsafe {
        let muted = !endpoint.GetMute()?.as_bool();
        endpoint.SetMute(muted, std::ptr::null())?;
        Ok(muted)
    })
}

/// A percentage, or a change such as `+10` from `current`.
fn parse_level(text: &str, current: u32) -> Option<u32> {
    let text = text.trim().trim_end_matches('%');
    let number: i64 = text.trim_start_matches('+').parse().ok()?;
    let level = if text.starts_with(['+', '-']) {
        i64::from(current) + number
    } else {
        number
    };
    Some(level.clamp(0, 100) as u32)
}

fn bar(percent: u32) -> String {
    const CELLS: u32 = 20;
    let filled = (percent.min(100) * CELLS + 50) / 100;
    format!(
        "{}{}",
        "█".repeat(filled as usize),
        "░".repeat((CELLS - filled) as usize)
    )
}

pub(super) fn volume_rows(ask: &Ask, out: &mut Vec<Row>) {
    let (current, muted) = match read_level(eRender) {
        Ok(state) => state,
        Err(err) => {
            out.push(Row::hint(
                "Volume is not available",
                err.to_string(),
                "vol ",
            ));
            return;
        }
    };
    let row = |level: u32| {
        Row::call(
            format!("Set Volume to {level}%"),
            format!("Now {current}%{}", if muted { ", muted" } else { "" }),
            "volume",
            "Set Volume",
            level.to_string(),
        )
        .text(bar(level))
    };
    if let Some(level) = parse_level(ask.text, current) {
        out.push(row(level));
    }
    if ask.text.is_empty() {
        out.push(
            Row::call(
                if muted { "Unmute" } else { "Mute" },
                format!("Volume is {current}%"),
                "mute",
                if muted { "Unmute" } else { "Mute" },
                "",
            )
            .text(bar(current)),
        );
        out.extend([100, 75, 50, 25, 10].map(row));
    }
}

pub(super) fn mic_rows(ask: &Ask, out: &mut Vec<Row>) {
    let (current, muted) = match read_level(eCapture) {
        Ok(state) => state,
        Err(err) => {
            out.push(Row::hint("No microphone", err.to_string(), "mic"));
            return;
        }
    };
    let state = if muted { "Muted" } else { "On" };
    if let Some(level) = parse_level(ask.text, current) {
        out.push(Row::call(
            format!("Set Microphone to {level}%"),
            format!("Now {current}%"),
            "mic_level",
            "Set Level",
            level.to_string(),
        ));
        return;
    }
    out.push(
        mic_entry()
            .meta("Microphone", state)
            .meta("Level", format!("{current}%")),
    );
}

fn mic_entry() -> Row {
    Row::call(
        "Toggle Microphone",
        "Mute or unmute the default microphone",
        "mic_mute",
        "Toggle Microphone",
        "",
    )
}

/// The fixed entry lets a hotkey mute the microphone without opening Wincast.
pub(super) fn mic_entry_by_key(key: &str) -> Option<Row> {
    (key == "toggle").then(|| mic_entry().entry("toggle", "mic mute unmute microphone"))
}

pub(super) fn mic_root(ask: &Ask, out: &mut Vec<Row>) {
    if words_match(ask.text, "Toggle Microphone", "mic mute unmute") {
        out.extend(mic_entry_by_key("toggle"));
    }
}

// ---- Brightness ----

const IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS: u32 = 0x0023_0498;
const IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS: u32 = 0x0023_049C;
const DISPLAYPOLICY_BOTH: u8 = 3;

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: The handle came from CreateFileW and is closed once.
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
    }
}

fn built_in_display() -> Result<Handle> {
    // SAFETY: The device name is a constant and no security attributes are passed.
    unsafe {
        CreateFileW(
            w!(r"\\.\LCD"),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .map(Handle)
    .map_err(|_| anyhow!("Only the built-in display of a laptop can be adjusted"))
}

/// Policy, brightness on mains power, brightness on battery.
fn read_brightness() -> Result<[u8; 3]> {
    let display = built_in_display()?;
    let mut state = [0u8; 3];
    let mut returned = 0;
    // SAFETY: The output buffer is the three-byte DISPLAY_BRIGHTNESS structure.
    unsafe {
        DeviceIoControl(
            display.0,
            IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS,
            None,
            0,
            Some(state.as_mut_ptr().cast()),
            state.len() as u32,
            Some(&mut returned),
            None,
        )
    }
    .map_err(|_| anyhow!("This display does not report its brightness"))?;
    Ok(state)
}

fn current_brightness() -> Result<u32> {
    let [_, mains, battery] = read_brightness()?;
    let on_battery = super::power::on_battery();
    Ok(u32::from(if on_battery { battery } else { mains }))
}

fn set_brightness(percent: u32) -> Result<()> {
    let display = built_in_display()?;
    let level = percent.min(100) as u8;
    let state = [DISPLAYPOLICY_BOTH, level, level];
    let mut returned = 0;
    // SAFETY: The input buffer is the three-byte DISPLAY_BRIGHTNESS structure.
    unsafe {
        DeviceIoControl(
            display.0,
            IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS,
            Some(state.as_ptr().cast()),
            state.len() as u32,
            None,
            0,
            Some(&mut returned),
            None,
        )
    }
    .map_err(|err| anyhow!("The display refused the change: {err}"))
}

pub(super) fn brightness_rows(ask: &Ask, out: &mut Vec<Row>) {
    let current = match current_brightness() {
        Ok(current) => current,
        Err(err) => {
            out.push(Row::hint(
                "Brightness is not available",
                err.to_string(),
                "bright ",
            ));
            return;
        }
    };
    let row = |level: u32| {
        Row::call(
            format!("Set Brightness to {level}%"),
            format!("Now {current}%"),
            "brightness",
            "Set Brightness",
            level.to_string(),
        )
        .text(bar(level))
    };
    if let Some(level) = parse_level(ask.text, current) {
        out.push(row(level));
    } else if ask.text.is_empty() {
        out.extend([100, 75, 50, 25, 10].map(row));
    }
}

// ---- Disks ----

struct Disk {
    root: String,
    label: String,
    free: u64,
    total: u64,
}

fn disks() -> Vec<Disk> {
    const REMOVABLE: u32 = 2;
    const FIXED: u32 = 3;
    // SAFETY: The call has no parameters.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|index| mask >> index & 1 == 1)
        .filter_map(|index| {
            let root = format!("{}:\\", char::from(b'A' + index));
            let wide = HSTRING::from(&root);
            // Network drives can block for many seconds, so only local ones are read.
            // SAFETY: `wide` is a terminated string that outlives each call.
            let kind = unsafe { GetDriveTypeW(&wide) };
            if !matches!(kind, REMOVABLE | FIXED) {
                return None;
            }
            let (mut free, mut total) = (0, 0);
            let mut label = [0u16; 64];
            // SAFETY: The out pointers and the buffer live for the duration of the calls.
            unsafe {
                GetDiskFreeSpaceExW(&wide, Some(&mut free), Some(&mut total), None).ok()?;
                let _ = GetVolumeInformationW(&wide, Some(&mut label), None, None, None, None);
            }
            let end = label.iter().position(|unit| *unit == 0).unwrap_or(0);
            Some(Disk {
                root,
                label: String::from_utf16_lossy(&label[..end]),
                free,
                total,
            })
        })
        .filter(|disk| disk.total > 0)
        .collect()
}

fn size(bytes: u64) -> String {
    let gb = bytes as f64 / GB;
    match gb {
        1000.0.. => format!("{:.2} TB", gb / 1024.0),
        10.0.. => format!("{gb:.0} GB"),
        _ => format!("{gb:.1} GB"),
    }
}

pub(super) fn disk_rows(ask: &Ask, out: &mut Vec<Row>) {
    for disk in disks() {
        if !words_match(ask.text, &disk.root, &disk.label) {
            continue;
        }
        let used = disk.total - disk.free.min(disk.total);
        let percent = (used as f64 / disk.total as f64 * 100.0).round() as u32;
        let name = if disk.label.is_empty() {
            "Local Disk"
        } else {
            &disk.label
        };
        out.push(
            Row::open(
                format!("{} free on {}", size(disk.free), &disk.root[..2]),
                format!("{name} · {percent}% used of {}", size(disk.total)),
                &disk.root,
            )
            .text(bar(percent))
            .meta("Free", size(disk.free))
            .meta("Used", size(used))
            .meta("Total", size(disk.total)),
        );
    }
    if ask.text.is_empty() {
        out.push(Row::open(
            "Storage Settings",
            "See what takes up space",
            "ms-settings:storagesense",
        ));
        out.push(Row::open(
            "Disk Cleanup",
            "Remove temporary files",
            "cleanmgr.exe",
        ));
    }
}

// ---- System facts ----

fn registry_text(key: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut buffer = [0u16; 256];
    let mut bytes = size_of_val(&buffer) as u32;
    // SAFETY: `bytes` is the size of `buffer`, and both outlive the call.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            name,
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    let end = buffer.iter().position(|unit| *unit == 0)?;
    status
        .is_ok()
        .then(|| String::from_utf16_lossy(&buffer[..end]).trim().to_owned())
}

fn registry_number(key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    // SAFETY: `value` is exactly the size passed in `bytes`.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut bytes),
        )
    };
    status.is_ok().then_some(value)
}

fn windows_version() -> Option<String> {
    let key = w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let build = registry_text(key, w!("CurrentBuildNumber"))?;
    let release = registry_text(key, w!("DisplayVersion")).unwrap_or_default();
    let edition = registry_text(key, w!("EditionID")).unwrap_or_default();
    let revision = registry_number(key, w!("UBR")).unwrap_or(0);
    // The product name in the registry still says Windows 10 on Windows 11.
    let major = if build.parse::<u32>().unwrap_or(0) >= 22_000 {
        11
    } else {
        10
    };
    let edition = if edition == "Professional" {
        "Pro"
    } else {
        &edition
    };
    Some(format!(
        "Windows {major} {edition} {release} ({build}.{revision})"
    ))
}

pub(super) fn info_rows(ask: &Ask, out: &mut Vec<Row>) {
    let mut memory = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `memory` is a valid structure that carries its own size.
    let _ = unsafe { GlobalMemoryStatusEx(&mut memory) };
    let used = memory.ullTotalPhys - memory.ullAvailPhys;
    // SAFETY: The call has no parameters.
    let up = (unsafe { GetTickCount64() } / 1000) as i64;
    let cpu_key = w!(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0");
    let bios_key = w!(r"HARDWARE\DESCRIPTION\System\BIOS");
    let threads = std::thread::available_parallelism().map_or(0, usize::from);
    let maker = registry_text(bios_key, w!("SystemManufacturer")).unwrap_or_default();
    let model = registry_text(bios_key, w!("SystemProductName")).unwrap_or_default();
    let facts = [
        (
            "Uptime",
            duration_text(up),
            format!("Started {}", format_local(now_epoch_secs() - up)),
        ),
        (
            "Memory",
            format!("{} of {} used", size(used), size(memory.ullTotalPhys)),
            format!("{}% in use", memory.dwMemoryLoad),
        ),
        (
            "Windows",
            windows_version().unwrap_or_default(),
            "Windows version".into(),
        ),
        (
            "Processor",
            registry_text(cpu_key, w!("ProcessorNameString")).unwrap_or_default(),
            format!("Processor, {threads} threads"),
        ),
        (
            "Model",
            format!("{maker} {model}").trim().to_owned(),
            "PC model".into(),
        ),
        (
            "Name",
            std::env::var("COMPUTERNAME").unwrap_or_default(),
            "Computer name".into(),
        ),
        (
            "User",
            std::env::var("USERNAME").unwrap_or_default(),
            "Signed-in user".into(),
        ),
    ];
    let shown: Vec<_> = facts
        .into_iter()
        .filter(|(name, value, note)| !value.is_empty() && words_match(ask.text, name, note))
        .collect();
    let report: Vec<String> = shown
        .iter()
        .map(|(name, value, _)| format!("{name}: {value}"))
        .collect();
    let count = report.len();
    out.extend(
        shown
            .into_iter()
            .map(|(_, value, note)| Row::value(value, note)),
    );
    if count > 1 {
        out.push(Row::copy(
            "Copy Everything",
            "For a support request",
            report.join("\n"),
        ));
    }
}

// ---- Environment variables ----

pub(super) fn env_rows(ask: &Ask, out: &mut Vec<Row>) {
    let mut variables: Vec<(String, String)> = std::env::vars()
        .filter(|(name, value)| {
            words_match(ask.text, name, "")
                || value.to_lowercase().contains(&ask.text.to_lowercase())
        })
        .collect();
    variables.sort_by_key(|(name, _)| {
        let exact = name.eq_ignore_ascii_case(ask.text);
        (!exact, name.to_lowercase())
    });
    for (name, value) in variables {
        let is_list = value.contains(";") && value.contains('\\');
        let shown = if is_list {
            value.replace(';', "\n")
        } else {
            value.clone()
        };
        out.push(
            Row::copy(name, super::row::one_line(&value), &value)
                .code(shown)
                .action("edit_env", "Edit Environment Variables", ""),
        );
    }
}

// ---- Window tricks ----

const WINDOW_ENTRIES: [(&str, &str, &str, u8); 5] = [
    (
        "top",
        "Keep Window on Top",
        "Pin or unpin the active window above the others",
        0,
    ),
    (
        "opacity-100",
        "Window Opacity 100%",
        "Make the active window solid again",
        100,
    ),
    (
        "opacity-90",
        "Window Opacity 90%",
        "Make the active window slightly see-through",
        90,
    ),
    (
        "opacity-75",
        "Window Opacity 75%",
        "Make the active window see-through",
        75,
    ),
    (
        "opacity-50",
        "Window Opacity 50%",
        "Make the active window half see-through",
        50,
    ),
];

pub(super) fn window_entry(key: &str) -> Option<Row> {
    let (key, title, about, _) = WINDOW_ENTRIES.into_iter().find(|(id, ..)| *id == key)?;
    Some(
        Row::call(title, about, "window", title, key)
            .entry(key, "always on top pin transparent transparency opacity"),
    )
}

pub(super) fn window_rows(ask: &Ask, out: &mut Vec<Row>) {
    if let Some(percent) = parse_level(ask.text, 100).filter(|percent| *percent >= 20) {
        out.push(Row::call(
            format!("Window Opacity {percent}%"),
            "Applies to the window behind Wincast",
            "window",
            "Set Opacity",
            format!("opacity-{percent}"),
        ));
        return;
    }
    for (key, title, about, _) in WINDOW_ENTRIES {
        if words_match(ask.text, title, "always transparent") {
            out.push(Row::call(title, about, "window", title, key));
        }
    }
}

pub(super) fn window_root(ask: &Ask, out: &mut Vec<Row>) {
    for (key, title, ..) in WINDOW_ENTRIES {
        if words_match(ask.text, title, "always pin transparent transparency") {
            out.extend(window_entry(key));
        }
    }
}

fn change_window(key: &str, hwnd: isize) -> Result<String> {
    let hwnd = HWND(hwnd as *mut _);
    // SAFETY: IsWindow accepts any value, and later calls fail cleanly if the window closes.
    unsafe {
        if hwnd.is_invalid() || !IsWindow(Some(hwnd)).as_bool() {
            return Err(anyhow!("Switch to the window first, then open Wincast"));
        }
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if let Some(percent) = key.strip_prefix("opacity-") {
            let percent: u32 = percent.parse()?;
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED.0 as isize);
            let alpha = (percent.clamp(20, 100) * 255 / 100) as u8;
            SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA)
                .map_err(|_| anyhow!("That window does not allow it"))?;
            return Ok(format!("Window opacity {percent}%"));
        }
        let pinned = style & WS_EX_TOPMOST.0 as isize != 0;
        let place = if pinned { HWND_NOTOPMOST } else { HWND_TOPMOST };
        SetWindowPos(
            hwnd,
            Some(place),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
        .map_err(|_| anyhow!("That window runs as administrator and cannot be changed"))?;
        Ok(if pinned {
            "Window is no longer on top"
        } else {
            "Window stays on top"
        }
        .into())
    }
}

// ---- Actions ----

pub(super) fn run(run: &Run) -> Result<ExecOutcome> {
    let level = || {
        run.payload
            .parse::<u32>()
            .map_err(|_| anyhow!("Unknown level"))
    };
    match run.action {
        "volume" => {
            set_level(eRender, level()?)?;
            Ok(ExecOutcome::RefreshAndToast(format!(
                "Volume {}%",
                level()?
            )))
        }
        "mute" => {
            let muted = toggle_mute(eRender)?;
            Ok(ExecOutcome::RefreshAndToast(
                if muted { "Muted" } else { "Unmuted" }.into(),
            ))
        }
        "mic_level" => {
            set_level(eCapture, level()?)?;
            Ok(ExecOutcome::RefreshAndToast(format!(
                "Microphone {}%",
                level()?
            )))
        }
        "mic_mute" => {
            let muted = toggle_mute(eCapture)?;
            Ok(ExecOutcome::RefreshAndToast(
                if muted {
                    "Microphone muted"
                } else {
                    "Microphone on"
                }
                .into(),
            ))
        }
        "brightness" => {
            set_brightness(level()?)?;
            Ok(ExecOutcome::RefreshAndToast(format!(
                "Brightness {}%",
                level()?
            )))
        }
        "edit_env" => {
            crate::platform::launch::shell_execute_on_monitor(
                crate::platform::launch::LaunchOptions {
                    verb: "open",
                    file: "rundll32.exe",
                    args: Some("sysdm.cpl,EditEnvironmentVariables"),
                    dir: None,
                    target_monitor: run.env.target_monitor,
                    follow_new_window: false,
                },
            )?;
            Ok(ExecOutcome::Hide)
        }
        "window" => {
            let message = change_window(run.payload, run.env.previous_hwnd)?;
            Ok(ExecOutcome::Toast(message))
        }
        other => Err(anyhow!("Unknown action {other}")),
    }
}

/// Whether `path` is on a drive this PC can read without the network.
pub(super) fn is_local(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|text| !text.starts_with(r"\\") || text.starts_with(r"\\?\"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_are_absolute_or_relative_and_clamped() {
        assert_eq!(parse_level("40", 10), Some(40));
        assert_eq!(parse_level("40%", 10), Some(40));
        assert_eq!(parse_level("+10", 95), Some(100));
        assert_eq!(parse_level("-20", 10), Some(0));
        assert_eq!(parse_level("500", 10), Some(100));
        assert_eq!(parse_level("loud", 10), None);
        assert_eq!(bar(50).chars().filter(|c| *c == '█').count(), 10);
        assert_eq!(bar(250).chars().count(), 20);
    }

    #[test]
    fn this_pc_reports_its_disks_and_version() {
        let disks = disks();
        let system = std::env::var("SystemDrive").unwrap();
        assert!(
            disks
                .iter()
                .any(|disk| disk.root.starts_with(&system) && disk.total > 0)
        );
        assert!(disks.iter().all(|disk| disk.free <= disk.total));
        assert!(windows_version().unwrap().starts_with("Windows 1"));
    }

    #[test]
    fn sizes_use_the_largest_sensible_unit() {
        assert_eq!(size(5 * 1024 * 1024 * 1024), "5.0 GB");
        assert_eq!(size(120 * 1024 * 1024 * 1024), "120 GB");
        assert_eq!(size(2048 * 1024 * 1024 * 1024), "2.00 TB");
    }

    #[test]
    fn window_changes_need_a_real_window() {
        assert!(change_window("top", 0).is_err());
        assert!(
            WINDOW_ENTRIES
                .iter()
                .all(|(key, ..)| window_entry(key).is_some())
        );
    }
}
