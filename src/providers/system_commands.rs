use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::{ERROR_SUCCESS, FreeLibrary, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_VALUE_TYPE, RegCloseKey,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_VOLUME_MUTE,
};
use windows::Win32::UI::Shell::{
    SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHEmptyRecycleBinW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
};
use windows::core::{PCWSTR, s, w};

use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext, ResultItem,
    ViewMode,
};
use crate::indexer::service::launch_elevated_service_action;
use crate::platform::launch::open_on_monitor;
use crate::providers::Provider;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct CommandDef {
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    badge: &'static str,
    symbol: &'static str,
    destructive: bool,
    keywords: &'static [&'static str],
}

const COMMANDS: &[CommandDef] = &[
    CommandDef {
        id: "sys:settings",
        title: "Wincast Settings",
        subtitle: "Configure hotkey, appearance, file search, and AI",
        badge: "Settings",
        symbol: "settings",
        destructive: false,
        keywords: &[
            "settings",
            "preferences",
            "config",
            "hotkey",
            "theme",
            "ai",
            "options",
        ],
    },
    CommandDef {
        id: "mode:clipboard",
        title: "Clipboard History",
        subtitle: "Browse and paste recent text and image copies",
        badge: "Command",
        symbol: "clipboard",
        destructive: false,
        keywords: &["cb", "clip", "clipboard", "history", "paste"],
    },
    CommandDef {
        id: "sys:pause_clipboard",
        title: "Pause Clipboard History (5 min)",
        subtitle: "Temporarily pause recording new clipboard entries for 5 minutes",
        badge: "System",
        symbol: "clipboard_pause",
        destructive: false,
        keywords: &[
            "pause",
            "clipboard",
            "history",
            "privacy",
            "incognito",
            "stop",
        ],
    },
    CommandDef {
        id: "sys:resume_clipboard",
        title: "Resume Clipboard History",
        subtitle: "Resume recording clipboard history immediately",
        badge: "System",
        symbol: "clipboard_resume",
        destructive: false,
        keywords: &["resume", "clipboard", "history", "start", "enable"],
    },
    CommandDef {
        id: "mode:files",
        title: "Search Files",
        subtitle: "Find local files across your folders",
        badge: "Command",
        symbol: "files",
        destructive: false,
        keywords: &["files", "file", "find", "search", "documents"],
    },
    CommandDef {
        id: "mode:window_mgr",
        title: "Window Management",
        subtitle: "Snap, tile, move windows across monitors & switch virtual desktops",
        badge: "Command",
        symbol: "window",
        destructive: false,
        keywords: &[
            "window",
            "windows",
            "snap",
            "tile",
            "layout",
            "wm",
            "desktop",
            "virtual",
            "workspace",
            "switch",
        ],
    },
    CommandDef {
        id: "mode:kill_process",
        title: "Kill Process",
        subtitle: "Search and terminate running processes",
        badge: "Command",
        symbol: "kill",
        destructive: false,
        keywords: &[
            "kill",
            "kp",
            "process",
            "processes",
            "terminate",
            "end",
            "task",
            "stop",
            "force",
            "quit",
            "pid",
            "ram",
            "memory",
        ],
    },
    CommandDef {
        id: "mode:smart_paste",
        title: "Smart Paste",
        subtitle: "Translate any language to English, clean text, or polish with AI and paste",
        badge: "Command",
        symbol: "smart_paste",
        destructive: false,
        keywords: &[
            "smart",
            "paste",
            "sp",
            "translate",
            "english",
            "chinese",
            "japanese",
            "vietnamese",
            "clean",
            "grammar",
            "rewrite",
        ],
    },
    CommandDef {
        id: "mode:snippets",
        title: "Snippets",
        subtitle: "Expand dynamic text templates into the active app",
        badge: "Command",
        symbol: "snippets",
        destructive: false,
        keywords: &["snippet", "snippets", "snip", "template", "expand"],
    },
    CommandDef {
        id: "mode:quicklinks",
        title: "Quicklinks",
        subtitle: "Launch web searches and custom bookmarks",
        badge: "Command",
        symbol: "quicklinks",
        destructive: false,
        keywords: &["quicklink", "quicklinks", "ql", "web", "bookmark"],
    },
    CommandDef {
        id: "mode:plugins",
        title: "Plugins",
        subtitle: "Browse small built-in tools and turn them on or off",
        badge: "Command",
        symbol: "plugin",
        destructive: false,
        keywords: &["plugins", "plugin", "extensions", "tools", "addons"],
    },
    CommandDef {
        id: "mode:ai_chat",
        title: "Ask AI",
        subtitle: "Chat with OpenAI, Anthropic, Gemini, or local Ollama",
        badge: "Command",
        symbol: "ai",
        destructive: false,
        keywords: &[
            "ai", "ask", "chat", "llm", "gpt", "claude", "gemini", "ollama",
        ],
    },
    CommandDef {
        id: "sys:lock",
        title: "Lock Screen",
        subtitle: "Lock your Windows workstation immediately",
        badge: "System",
        symbol: "lock",
        destructive: false,
        keywords: &["lock", "screen", "workstation", "security"],
    },
    CommandDef {
        id: "sys:sleep",
        title: "Sleep",
        subtitle: "Put Windows into low-power sleep state",
        badge: "System",
        symbol: "sleep",
        destructive: false,
        keywords: &["sleep", "suspend", "standby", "power"],
    },
    CommandDef {
        id: "sys:empty_recycle_bin",
        title: "Empty Recycle Bin",
        subtitle: "Permanently remove all items from the Recycle Bin",
        badge: "System",
        symbol: "trash",
        destructive: true,
        keywords: &["empty", "recycle", "bin", "trash", "clean"],
    },
    CommandDef {
        id: "sys:toggle_theme",
        title: "Toggle Windows Dark/Light Mode",
        subtitle: "Switch Windows Apps and System appearance between Dark and Light",
        badge: "System",
        symbol: "theme",
        destructive: false,
        keywords: &["dark", "light", "theme", "mode", "appearance", "toggle"],
    },
    CommandDef {
        id: "sys:restart_explorer",
        title: "Restart Windows Explorer",
        subtitle: "Restart taskbar and Windows Shell (explorer.exe)",
        badge: "System",
        symbol: "restart_explorer",
        destructive: false,
        keywords: &["restart", "explorer", "taskbar", "shell"],
    },
    CommandDef {
        id: "sys:installed_apps",
        title: "Open Installed Apps Settings",
        subtitle: "Open Windows Settings -> Apps -> Installed Apps",
        badge: "System",
        symbol: "apps",
        destructive: false,
        keywords: &["installed", "apps", "uninstall", "programs", "settings"],
    },
    CommandDef {
        id: "sys:refresh_apps",
        title: "Refresh Apps Index",
        subtitle: "Rescan Start Menu and Microsoft Store applications",
        badge: "System",
        symbol: "refresh",
        destructive: false,
        keywords: &["refresh", "reindex", "rescan", "apps"],
    },
    CommandDef {
        id: "sys:rebuild_files",
        title: "Rebuild File Index",
        subtitle: "Rescan local drives and update native file search index",
        badge: "System",
        symbol: "index_rebuild",
        destructive: false,
        keywords: &[
            "files",
            "index",
            "rebuild",
            "rescan",
            "reindex",
            "everything",
        ],
    },
    CommandDef {
        id: "sys:enable_ntfs_index",
        title: "Enable Instant Whole-Disk NTFS Index",
        subtitle: "Install WincastNtfsIndex service for instant MFT/USN search (one-time UAC)",
        badge: "System",
        symbol: "index_fast",
        destructive: false,
        keywords: &[
            "ntfs",
            "everything",
            "service",
            "whole",
            "disk",
            "mft",
            "usn",
            "files",
        ],
    },
    CommandDef {
        id: "sys:disable_ntfs_index",
        title: "Disable Whole-Disk NTFS Index Service",
        subtitle: "Uninstall WincastNtfsIndex service and revert to zero-admin local index",
        badge: "System",
        symbol: "index_fast_off",
        destructive: true,
        keywords: &["ntfs", "uninstall", "disable", "service", "files"],
    },
    CommandDef {
        id: "sys:media_play_pause",
        title: "Play / Pause Media",
        subtitle: "Toggle playback in Spotify, YouTube, or active media player",
        badge: "System",
        symbol: "media_play",
        destructive: false,
        keywords: &["play", "pause", "media", "music", "spotify", "audio"],
    },
    CommandDef {
        id: "sys:media_next",
        title: "Next Track",
        subtitle: "Skip to the next media track",
        badge: "System",
        symbol: "media_next",
        destructive: false,
        keywords: &["next", "skip", "track", "song", "media", "music"],
    },
    CommandDef {
        id: "sys:media_prev",
        title: "Previous Track",
        subtitle: "Go back to the previous media track",
        badge: "System",
        symbol: "media_previous",
        destructive: false,
        keywords: &[
            "previous", "prev", "back", "track", "song", "media", "music",
        ],
    },
    CommandDef {
        id: "sys:volume_mute",
        title: "Mute / Unmute Volume",
        subtitle: "Toggle Windows system audio mute",
        badge: "System",
        symbol: "mute",
        destructive: false,
        keywords: &["mute", "unmute", "volume", "sound", "audio", "silent"],
    },
    CommandDef {
        id: "sys:task_manager",
        title: "Open Task Manager",
        subtitle: "Launch Windows Task Manager (taskmgr.exe)",
        badge: "System",
        symbol: "task_manager",
        destructive: false,
        keywords: &["task", "manager", "taskmgr", "processes", "cpu", "ram"],
    },
    CommandDef {
        id: "sys:windows_settings",
        title: "Open Windows Settings",
        subtitle: "Open the Windows Settings app",
        badge: "System",
        symbol: "windows_settings",
        destructive: false,
        keywords: &["windows", "settings", "control", "panel", "system"],
    },
    CommandDef {
        id: "sys:scripts_folder",
        title: "Open Scripts Folder",
        subtitle: "Open Wincast custom script commands folder in File Explorer",
        badge: "System",
        symbol: "script",
        destructive: false,
        keywords: &["scripts", "script", "folder", "custom", "commands"],
    },
    CommandDef {
        id: "sys:copy_ip",
        title: "Copy Local IP Address",
        subtitle: "Detect and copy this PC's local IPv4 address",
        badge: "System",
        symbol: "network",
        destructive: false,
        keywords: &["ip", "ipv4", "address", "network", "local", "wifi"],
    },
    CommandDef {
        id: "sys:restart_pc",
        title: "Restart PC",
        subtitle: "Reboot Windows immediately",
        badge: "System",
        symbol: "restart",
        destructive: true,
        keywords: &["restart", "reboot", "power", "pc", "computer"],
    },
    CommandDef {
        id: "sys:shutdown_pc",
        title: "Shut Down PC",
        subtitle: "Power off Windows immediately",
        badge: "System",
        symbol: "power",
        destructive: true,
        keywords: &["shutdown", "shut down", "power off", "turn off", "pc"],
    },
];

pub struct SystemCommandsProvider {
    on_refresh_apps: Option<Arc<dyn Fn() + Send + Sync>>,
    on_rebuild_files: Option<Arc<dyn Fn() + Send + Sync>>,
    ntfs_active: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl SystemCommandsProvider {
    pub fn new(
        on_refresh_apps: Option<Arc<dyn Fn() + Send + Sync>>,
        on_rebuild_files: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        Self {
            on_refresh_apps,
            on_rebuild_files,
            ntfs_active: None,
        }
    }

    pub fn with_ntfs_status(mut self, check: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.ntfs_active = Some(check);
        self
    }
}

impl Default for SystemCommandsProvider {
    fn default() -> Self {
        Self::new(None, None)
    }
}

pub fn describe(id: &str) -> Option<(&'static str, &'static str)> {
    COMMANDS
        .iter()
        .find(|c| c.id == id)
        .map(|c| (c.title, c.symbol))
}

impl Provider for SystemCommandsProvider {
    fn id(&self) -> &'static str {
        "system_commands"
    }

    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(mode, ViewMode::Root)
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if !matches!(ctx.mode, ViewMode::Root) || ctx.is_cancelled() {
            return Vec::new();
        }
        let q = ctx.query.trim().to_lowercase();
        let ntfs_is_active =
            std::cell::LazyCell::new(|| self.ntfs_active.as_ref().map(|check| check()));
        let sys_disabled = ctx.prefs.disabled_providers.contains("system_commands");
        let mut results = Vec::new();

        for cmd in COMMANDS {
            if sys_disabled && !cmd.id.starts_with("mode:") && cmd.id != "sys:settings" {
                continue;
            }
            let score = if q.is_empty() {
                if cmd.id.starts_with("mode:")
                    || cmd.id == "sys:settings"
                    || ctx.prefs.favorites.iter().any(|fav| fav == cmd.id)
                {
                    200
                } else {
                    continue;
                }
            } else if let Some(s) = score_command(&q, cmd) {
                s
            } else {
                continue;
            };
            let required_status = match cmd.id {
                "sys:enable_ntfs_index" => Some(false),
                // Keep explicit "uninstall" reachable even if an installed NTFS service is stopped.
                "sys:disable_ntfs_index" if !q.contains("uninstall") => Some(true),
                _ => None,
            };
            if let Some(required) = required_status
                && let Some(active) = *ntfs_is_active
                && active != required
            {
                continue;
            }
            let primary = if cmd.destructive {
                ActionItem::destructive("run", cmd.title, "Enter")
            } else {
                ActionItem::new("run", cmd.title, "Enter")
            };
            results.push(ResultItem {
                id: cmd.id.to_string(),
                provider_id: self.id(),
                title: cmd.title.to_string(),
                subtitle: cmd.subtitle.to_string(),
                badge: cmd.badge.to_string(),
                icon: IconSource::Symbol(cmd.symbol.to_string()),
                score,
                preview: PreviewContent::None,
                actions: vec![primary],
                keywords: cmd.keywords.iter().map(|s| (*s).to_string()).collect(),
            });
        }
        results
    }

    fn execute(&self, item_id: &str, _action_id: &str, env: &ExecEnv) -> Result<ExecOutcome> {
        match item_id {
            "sys:settings" => Ok(ExecOutcome::OpenSettings),
            "mode:clipboard" => Ok(ExecOutcome::SwitchMode(ViewMode::Clipboard)),
            "sys:pause_clipboard" => Ok(ExecOutcome::PauseClipboard { minutes: 5 }),
            "sys:resume_clipboard" => Ok(ExecOutcome::PauseClipboard { minutes: 0 }),
            "mode:files" => Ok(ExecOutcome::SwitchMode(ViewMode::Files)),
            "mode:window_mgr" => Ok(ExecOutcome::SwitchMode(ViewMode::WindowManager)),
            "mode:kill_process" => Ok(ExecOutcome::SwitchMode(ViewMode::KillProcess)),
            "mode:smart_paste" => Ok(ExecOutcome::SwitchMode(ViewMode::SmartPaste)),
            "mode:snippets" => Ok(ExecOutcome::SwitchMode(ViewMode::Snippets)),
            "mode:quicklinks" => Ok(ExecOutcome::SwitchMode(ViewMode::Quicklinks)),
            "mode:plugins" => Ok(ExecOutcome::SwitchMode(crate::plugins::browse_mode())),
            "mode:ai_chat" => Ok(ExecOutcome::SwitchMode(ViewMode::AiChat)),
            "sys:lock" => {
                lock_workstation()?;
                Ok(ExecOutcome::Hide)
            }
            "sys:sleep" => {
                sleep_windows()?;
                Ok(ExecOutcome::Hide)
            }
            "sys:empty_recycle_bin" => Ok(ExecOutcome::Toast(empty_recycle_bin()?)),
            "sys:toggle_theme" => {
                let label = if toggle_dark_light_mode()? {
                    "Dark"
                } else {
                    "Light"
                };
                Ok(ExecOutcome::Toast(format!("Switched to {label} Mode")))
            }
            "sys:restart_explorer" => {
                restart_explorer()?;
                Ok(ExecOutcome::Toast("Restarted Windows Explorer".into()))
            }
            "sys:installed_apps" => {
                open_on_monitor("ms-settings:appsfeatures", env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "sys:refresh_apps" => {
                if let Some(cb) = &self.on_refresh_apps {
                    cb();
                }
                Ok(ExecOutcome::Toast("Apps index refreshed".into()))
            }
            "sys:rebuild_files" => {
                if let Some(cb) = &self.on_rebuild_files {
                    cb();
                }
                Ok(ExecOutcome::Toast("Rebuilding native file index…".into()))
            }
            "sys:enable_ntfs_index" => {
                launch_elevated_service_action(true)?;
                Ok(ExecOutcome::Toast(
                    "Requested UAC to install NTFS Index Service".into(),
                ))
            }
            "sys:disable_ntfs_index" => {
                launch_elevated_service_action(false)?;
                Ok(ExecOutcome::Toast(
                    "Requested UAC to uninstall NTFS Index Service".into(),
                ))
            }
            "sys:media_play_pause" => {
                send_media_vk(VK_MEDIA_PLAY_PAUSE)?;
                Ok(ExecOutcome::Hide)
            }
            "sys:media_next" => {
                send_media_vk(VK_MEDIA_NEXT_TRACK)?;
                Ok(ExecOutcome::Hide)
            }
            "sys:media_prev" => {
                send_media_vk(VK_MEDIA_PREV_TRACK)?;
                Ok(ExecOutcome::Hide)
            }
            "sys:volume_mute" => {
                send_media_vk(VK_VOLUME_MUTE)?;
                Ok(ExecOutcome::Hide)
            }
            "sys:task_manager" => {
                open_on_monitor("taskmgr.exe", env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "sys:windows_settings" => {
                open_on_monitor("ms-settings:", env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "sys:scripts_folder" => {
                let dir = env.data_dir.join("scripts");
                let _ = std::fs::create_dir_all(&dir);
                open_on_monitor(&dir.to_string_lossy(), env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "sys:copy_ip" => {
                let ip =
                    detect_local_ipv4().ok_or_else(|| anyhow!("Could not determine local IP"))?;
                Ok(ExecOutcome::CopyAndToast {
                    text: ip.clone(),
                    toast: format!("Copied IP: {ip}"),
                })
            }
            "sys:restart_pc" => {
                Command::new("shutdown.exe")
                    .args(["/r", "/t", "0"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()?;
                Ok(ExecOutcome::Hide)
            }
            "sys:shutdown_pc" => {
                Command::new("shutdown.exe")
                    .args(["/s", "/t", "0"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()?;
                Ok(ExecOutcome::Hide)
            }
            other => Err(anyhow!("Unknown system command: {other}")),
        }
    }
}

fn send_media_vk(vk: VIRTUAL_KEY) -> Result<()> {
    let mk = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let inputs = [mk(Default::default()), mk(KEYEVENTF_KEYUP)];
    let expected = inputs.len() as u32;
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent != expected {
        return Err(anyhow!(
            "SendInput injected {sent} of {expected} keyboard events"
        ));
    }
    Ok(())
}

fn detect_local_ipv4() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip().to_string())
}

fn score_command(q: &str, cmd: &CommandDef) -> Option<i64> {
    let title = cmd.title.to_lowercase();
    if title == q || cmd.keywords.contains(&q) {
        return Some(900);
    }
    if title.starts_with(q) {
        return Some(750);
    }
    if title.contains(q) || cmd.keywords.iter().any(|k| k.starts_with(q)) {
        return Some(550);
    }
    cmd.keywords.iter().any(|k| k.contains(q)).then_some(400)
}

fn lock_workstation() -> Result<()> {
    type LockFn = unsafe extern "system" fn() -> i32;
    let hmod = unsafe { GetModuleHandleW(w!("user32.dll")) }
        .or_else(|_| unsafe { LoadLibraryW(w!("user32.dll")) })?;
    let proc = unsafe { GetProcAddress(hmod, s!("LockWorkStation")) }
        .ok_or_else(|| anyhow!("LockWorkStation symbol not found"))?;
    let func: LockFn = unsafe { std::mem::transmute(proc) };
    if unsafe { func() } == 0 {
        return Err(anyhow!("LockWorkStation failed"));
    }
    Ok(())
}

fn sleep_windows() -> Result<()> {
    type SuspendFn = unsafe extern "system" fn(u8, u8, u8) -> u8;
    if let Ok(hmod) = unsafe { LoadLibraryW(w!("powrprof.dll")) } {
        let proc = unsafe { GetProcAddress(hmod, s!("SetSuspendState")) };
        let ok = proc
            .map(|p| unsafe {
                let func: SuspendFn = std::mem::transmute(p);
                func(0, 1, 0) != 0
            })
            .unwrap_or(false);
        unsafe {
            let _ = FreeLibrary(hmod);
        }
        if ok {
            return Ok(());
        }
    }
    Command::new("rundll32.exe")
        .args(["powrprof.dll,SetSuspendState", "0,1,0"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    Ok(())
}

fn empty_recycle_bin() -> Result<String> {
    let flags = SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND;
    match unsafe { SHEmptyRecycleBinW(None, PCWSTR::null(), flags) } {
        Ok(()) => Ok("Recycle Bin emptied".into()),
        Err(e) if e.code().0 as u32 == 0x8000_FFFF => Ok("Recycle Bin is already empty".into()),
        Err(e) => Err(anyhow!("Failed to empty Recycle Bin: {e}")),
    }
}

fn toggle_dark_light_mode() -> Result<bool> {
    let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let mut hkey = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            None,
            KEY_READ | KEY_WRITE,
            &mut hkey,
        )
    } != ERROR_SUCCESS
    {
        return Err(anyhow!("Failed to open Personalize registry key"));
    }
    let mut current: u32 = 1;
    let mut value_type = REG_VALUE_TYPE(0);
    let mut size = std::mem::size_of::<u32>() as u32;
    let _ = unsafe {
        RegQueryValueExW(
            hkey,
            w!("AppsUseLightTheme"),
            None,
            Some(&mut value_type),
            Some(&mut current as *mut u32 as *mut u8),
            Some(&mut size),
        )
    };
    let next_light: u32 = if current == 0 { 1 } else { 0 };
    let bytes = next_light.to_le_bytes();
    let r1 =
        unsafe { RegSetValueExW(hkey, w!("AppsUseLightTheme"), None, REG_DWORD, Some(&bytes)) };
    let r2 = unsafe {
        RegSetValueExW(
            hkey,
            w!("SystemUsesLightTheme"),
            None,
            REG_DWORD,
            Some(&bytes),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if r1 != ERROR_SUCCESS || r2 != ERROR_SUCCESS {
        return Err(anyhow!("Failed to write theme registry values"));
    }
    let param = crate::core::to_wide_null("ImmersiveColorSet");
    unsafe {
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(param.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            500,
            None,
        );
    }
    Ok(next_light == 0)
}

fn restart_explorer() -> Result<()> {
    let status = Command::new("taskkill.exe")
        .args(["/F", "/IM", "explorer.exe"])
        .creation_flags(CREATE_NO_WINDOW)
        .status()?;
    if !status.success() {
        return Err(anyhow!(
            "Failed to stop explorer.exe (taskkill exited with {status})"
        ));
    }
    Command::new("explorer.exe").spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;

    use super::*;
    use crate::core::types::SearchPrefs;

    fn query_context(query: &str) -> QueryContext {
        QueryContext {
            raw_query: query.into(),
            query: query.into(),
            mode: ViewMode::Root,
            generation: 1,
            cancel_gen: Arc::new(AtomicU64::new(1)),
            prefs: SearchPrefs::default(),
        }
    }

    #[test]
    fn ntfs_service_queries_offer_only_the_applicable_action() {
        for active in [false, true] {
            let provider =
                SystemCommandsProvider::default().with_ntfs_status(Arc::new(move || active));
            for (query, enable_matches, disable_matches) in [
                ("ntfs", true, true),
                ("service", true, true),
                ("index", true, true),
                ("mft", true, false),
                ("usn", true, false),
                ("disable", false, true),
                ("uninstall", false, true),
                ("disk", true, true),
            ] {
                let rows = provider.query(&query_context(query));
                assert_eq!(
                    rows.iter().any(|r| r.id == "sys:enable_ntfs_index"),
                    enable_matches && !active,
                    "{query}, active={active}"
                );
                let expect_disable = disable_matches && (active || query.contains("uninstall"));
                assert_eq!(
                    rows.iter().any(|r| r.id == "sys:disable_ntfs_index"),
                    expect_disable,
                    "{query}, active={active}"
                );
            }
        }
    }

    #[test]
    fn ntfs_check_runs_once_only_for_matching_service_commands() {
        use std::sync::atomic::Ordering;
        let checks = Arc::new(AtomicU64::new(0));
        let calls = checks.clone();
        let provider = SystemCommandsProvider::default().with_ntfs_status(Arc::new(move || {
            calls.fetch_add(1, Ordering::Relaxed);
            true
        }));
        for query in ["", "lock", "rebuild"] {
            provider.query(&query_context(query));
        }
        assert_eq!(checks.load(Ordering::Relaxed), 0);
        provider.query(&query_context("ntfs"));
        assert_eq!(checks.load(Ordering::Relaxed), 1);
        let rows = SystemCommandsProvider::default().query(&query_context("ntfs"));
        assert!(rows.iter().any(|r| r.id == "sys:enable_ntfs_index"));
        assert!(rows.iter().any(|r| r.id == "sys:disable_ntfs_index"));
    }

    #[test]
    fn disabling_system_commands_keeps_settings_and_modes_only() {
        let provider = SystemCommandsProvider::new(None, None);
        let mut prefs = SearchPrefs::default();
        prefs.disabled_providers.insert("system_commands".into());

        let mk = |q: &str| QueryContext {
            raw_query: q.into(),
            query: q.into(),
            mode: ViewMode::Root,
            generation: 1,
            cancel_gen: Arc::new(AtomicU64::new(1)),
            prefs: prefs.clone(),
        };

        assert!(provider.query(&mk("lock")).is_empty());
        assert!(provider.query(&mk("sleep")).is_empty());
        assert!(
            provider
                .query(&mk("settings"))
                .iter()
                .any(|r| r.id == "sys:settings")
        );
        assert!(
            provider
                .query(&mk("files"))
                .iter()
                .any(|r| r.id == "mode:files")
        );
    }

    #[test]
    fn pause_and_resume_clipboard_commands() {
        use crate::core::storage::Storage;
        use std::sync::Mutex;

        let provider = SystemCommandsProvider::new(None, None);
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let env = ExecEnv::new(0, storage, std::env::temp_dir());

        let pause = provider
            .execute("sys:pause_clipboard", "run", &env)
            .unwrap();
        assert!(matches!(pause, ExecOutcome::PauseClipboard { minutes: 5 }));

        let resume = provider
            .execute("sys:resume_clipboard", "run", &env)
            .unwrap();
        assert!(matches!(resume, ExecOutcome::PauseClipboard { minutes: 0 }));

        let kill_hits = provider.query(&QueryContext {
            raw_query: "kill".into(),
            query: "kill".into(),
            mode: ViewMode::Root,
            generation: 1,
            cancel_gen: Arc::new(AtomicU64::new(1)),
            prefs: SearchPrefs::default(),
        });
        assert!(kill_hits.iter().any(|r| r.id == "mode:kill_process"));
        let switch = provider.execute("mode:kill_process", "run", &env).unwrap();
        assert!(matches!(
            switch,
            ExecOutcome::SwitchMode(ViewMode::KillProcess)
        ));
    }
}
