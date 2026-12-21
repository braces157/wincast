use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::providers::windows_open::OpenWindowsProvider;
use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IBindCtx, IPersistFile, STGM_READ,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellLinkW, KF_FLAG_DEFAULT,
    SHGetKnownFolderItem, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, IsIconic, SW_MINIMIZE, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::{Interface, PCWSTR};

use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext, ResultItem,
    ViewMode,
};
use crate::platform::launch::{LaunchOptions, shell_execute_on_monitor};
use crate::providers::Provider;

const REFRESH_INTERVAL: Duration = Duration::from_secs(1800);
const MAX_START_MENU_DEPTH: usize = 16;

#[derive(Debug, Clone)]
pub enum AppLaunchTarget {
    FilePath(PathBuf),
    AppsFolderAumid(String),
}

#[derive(Debug, Clone)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub subtitle: String,
    pub target: AppLaunchTarget,
    pub keywords: Vec<String>,
}

pub struct AppsProvider {
    entries: Arc<RwLock<Vec<AppEntry>>>,
    refreshing: Arc<AtomicBool>,
}

impl AppsProvider {
    pub fn new() -> Self {
        let entries = Arc::new(RwLock::new(Vec::new()));
        let refreshing = Arc::new(AtomicBool::new(false));
        let bg_entries = Arc::clone(&entries);
        let bg_refreshing = Arc::clone(&refreshing);
        let _ = std::thread::Builder::new()
            .name("wincast-apps-scan".into())
            .spawn(move || {
                loop {
                    let _ = refresh_entries(&bg_entries, &bg_refreshing);
                    std::thread::sleep(REFRESH_INTERVAL);
                }
            });
        Self {
            entries,
            refreshing,
        }
    }

    pub fn refresh_now(&self) -> usize {
        refresh_entries(&self.entries, &self.refreshing)
            .unwrap_or_else(|| self.entries.read().map(|guard| guard.len()).unwrap_or(0))
    }

    pub fn refresh_handle(&self) -> Arc<dyn Fn() + Send + Sync> {
        let entries = Arc::clone(&self.entries);
        let refreshing = Arc::clone(&self.refreshing);
        Arc::new(move || {
            let _ = refresh_entries(&entries, &refreshing);
        })
    }

    pub fn toggle_or_launch(&self, app_id: &str, target_monitor: isize) -> Result<ExecOutcome> {
        let entry = self
            .find_entry_by_id(app_id)
            .ok_or_else(|| anyhow!("App not found: {app_id}"))?;
        if let Some(hwnd) = find_window_for_app(&entry.target) {
            unsafe {
                if GetForegroundWindow() == hwnd && !IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_MINIMIZE);
                } else {
                    if IsIconic(hwnd).as_bool() {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(hwnd);
                }
            }
            return Ok(ExecOutcome::Hide);
        }
        launch_target(&entry.target, false, target_monitor)?;
        Ok(ExecOutcome::Hide)
    }

    pub fn find_name_by_id(&self, app_id: &str) -> Option<String> {
        self.find_entry_by_id(app_id).map(|e| e.name)
    }

    pub fn find_entry_by_id(&self, app_id: &str) -> Option<AppEntry> {
        self.entries
            .read()
            .ok()?
            .iter()
            .find(|e| e.id == app_id)
            .cloned()
    }
}

struct RefreshGuard {
    flag: Arc<AtomicBool>,
}

impl RefreshGuard {
    fn try_acquire(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self {
                flag: Arc::clone(flag),
            })
    }
}

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

fn refresh_entries(
    entries: &Arc<RwLock<Vec<AppEntry>>>,
    refreshing: &Arc<AtomicBool>,
) -> Option<usize> {
    let _guard = RefreshGuard::try_acquire(refreshing)?;
    let scanned = scan_all_apps();
    let len = scanned.len();
    let old = match entries.write() {
        Ok(mut guard) => std::mem::replace(&mut *guard, scanned),
        Err(_) => return Some(len),
    };
    drop(old);
    Some(len)
}

impl Default for AppsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for AppsProvider {
    fn id(&self) -> &'static str {
        "apps"
    }

    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(mode, ViewMode::Root)
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if !matches!(ctx.mode, ViewMode::Root) || ctx.is_cancelled() {
            return Vec::new();
        }
        let q = ctx.query.trim().to_lowercase();
        let limit = if q.is_empty() { 15 } else { 40 };
        let Ok(guard) = self.entries.read() else {
            return Vec::new();
        };
        let mut matches: Vec<(i64, &AppEntry)> = Vec::new();
        for entry in guard.iter() {
            if ctx.is_cancelled() {
                break;
            }
            let Some(score) = (if q.is_empty() {
                Some(100)
            } else {
                match_score(&q, &entry.name, &entry.keywords)
            }) else {
                continue;
            };
            matches.push((score, entry));
        }
        matches.sort_by_key(|b| std::cmp::Reverse(b.0));
        let selected: Vec<(i64, AppEntry)> = matches
            .into_iter()
            .take(limit)
            .map(|(score, entry)| (score, entry.clone()))
            .collect();
        drop(guard);

        let mut results = Vec::with_capacity(selected.len());
        for (score, entry) in selected {
            let (icon, actions) = entry_icon_and_actions(&entry.target);
            results.push(ResultItem {
                id: entry.id,
                provider_id: self.id(),
                title: entry.name,
                subtitle: entry.subtitle,
                badge: "Application".into(),
                icon,
                score,
                preview: PreviewContent::None,
                actions,
                keywords: entry.keywords,
            });
        }
        results
    }

    fn execute(&self, item_id: &str, action_id: &str, env: &ExecEnv) -> Result<ExecOutcome> {
        if item_id == "apps:refresh" {
            return Ok(ExecOutcome::Toast(format!(
                "Indexed {} applications",
                self.refresh_now()
            )));
        }
        let entry = self
            .find_entry_by_id(item_id)
            .ok_or_else(|| anyhow!("Application entry not found"))?;
        match action_id {
            "" | "open" => {
                launch_target(&entry.target, false, env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "run_admin" => {
                launch_target(&entry.target, true, env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "reveal" => match &entry.target {
                AppLaunchTarget::FilePath(p) => {
                    reveal_in_explorer(p, env.target_monitor)?;
                    Ok(ExecOutcome::Hide)
                }
                AppLaunchTarget::AppsFolderAumid(_) => Ok(ExecOutcome::Toast(
                    "Store apps cannot be revealed in Explorer".into(),
                )),
            },
            "copy_path" => {
                let text = match &entry.target {
                    AppLaunchTarget::FilePath(p) => p.to_string_lossy().into_owned(),
                    AppLaunchTarget::AppsFolderAumid(a) => format!("shell:AppsFolder\\{a}"),
                };
                Ok(ExecOutcome::CopyAndToast {
                    text,
                    toast: format!("Copied path for {}", entry.name),
                })
            }
            other => Err(anyhow!("Unknown apps action: {other}")),
        }
    }
}

fn entry_icon_and_actions(target: &AppLaunchTarget) -> (IconSource, Vec<ActionItem>) {
    let mut actions = vec![ActionItem::new("open", "Open Application", "Enter")];
    let path = match target {
        AppLaunchTarget::FilePath(p) => {
            actions.extend([
                ActionItem::new("run_admin", "Run as Administrator", "Ctrl+Shift+Enter"),
                ActionItem::new("reveal", "Reveal in Explorer", "Ctrl+E"),
            ]);
            p.to_string_lossy().into_owned()
        }
        AppLaunchTarget::AppsFolderAumid(aumid) => format!("shell:AppsFolder\\{aumid}"),
    };
    actions.push(ActionItem::new("copy_path", "Copy Path", "Ctrl+C"));
    (IconSource::ShellPath(path), actions)
}

fn scan_all_apps() -> Vec<AppEntry> {
    let mut apps = Vec::new();
    let mut seen = HashSet::new();
    for var in ["ProgramData", "APPDATA"] {
        if let Ok(base) = std::env::var(var) {
            let root = PathBuf::from(base).join("Microsoft\\Windows\\Start Menu\\Programs");
            if root.is_dir() {
                walk_start_menu(&root, &mut apps, &mut seen);
            }
        }
    }
    for uwp in enumerate_apps_folder() {
        if seen.insert(uwp.name.to_lowercase()) {
            apps.push(uwp);
        }
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

fn walk_start_menu(dir: &Path, out: &mut Vec<AppEntry>, seen: &mut HashSet<String>) {
    walk_start_menu_inner(dir, out, seen, 0);
}

fn walk_start_menu_inner(
    dir: &Path,
    out: &mut Vec<AppEntry>,
    seen: &mut HashSet<String>,
    depth: usize,
) {
    if depth >= MAX_START_MENU_DEPTH {
        return;
    }
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            continue;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                continue;
            }
        }
        if file_type.is_dir() {
            walk_start_menu_inner(&path, out, seen, depth + 1);
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !matches!(ext.to_ascii_lowercase().as_str(), "lnk" | "exe" | "url") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|s| s.to_str()).map(str::trim) else {
            continue;
        };
        if name.is_empty() || is_skipped_shortcut(name) {
            continue;
        }
        let key = name.to_lowercase();
        if !seen.insert(key.clone()) {
            continue;
        }
        out.push(AppEntry {
            id: format!(
                "app:{}",
                blake3::hash(path.to_string_lossy().as_bytes()).to_hex()
            ),
            name: name.to_string(),
            subtitle: String::new(),
            target: AppLaunchTarget::FilePath(path),
            keywords: vec![key],
        });
    }
}

fn is_skipped_shortcut(name: &str) -> bool {
    let lower = name.to_lowercase();
    const SKIP: &[&str] = &[
        "uninstall",
        "unins0",
        "readme",
        "help",
        "documentation",
        "manual",
        "release notes",
        "license",
        "changelog",
        "website",
        "visit ",
        "web site",
    ];
    SKIP.iter().any(|needle| lower.contains(needle))
}

fn enumerate_apps_folder() -> Vec<AppEntry> {
    let mut apps = Vec::new();
    let should_uninit = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let _: windows::core::Result<()> = (|| unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        let enum_items: IEnumShellItems =
            folder.BindToHandler(None::<&IBindCtx>, &BHID_EnumItems)?;
        loop {
            let mut batch: [Option<IShellItem>; 16] = Default::default();
            let mut fetched = 0u32;
            let _ = enum_items.Next(&mut batch, Some(&mut fetched));
            if fetched == 0 {
                break;
            }
            for item in batch.into_iter().take(fetched as usize).flatten() {
                let Some(name) = shell_display_name(&item, SIGDN_NORMALDISPLAY) else {
                    continue;
                };
                if name.is_empty() || is_skipped_shortcut(&name) {
                    continue;
                }
                let Some(aumid) = shell_display_name(&item, SIGDN_PARENTRELATIVEPARSING) else {
                    continue;
                };
                if aumid.is_empty() {
                    continue;
                }
                apps.push(AppEntry {
                    id: format!("app:uwp:{}", blake3::hash(aumid.as_bytes()).to_hex()),
                    name: name.clone(),
                    subtitle: String::new(),
                    target: AppLaunchTarget::AppsFolderAumid(aumid.clone()),
                    keywords: vec![name.to_lowercase(), aumid.to_lowercase()],
                });
            }
        }
        Ok(())
    })();
    if should_uninit {
        unsafe { CoUninitialize() };
    }
    apps
}

unsafe fn shell_display_name(item: &IShellItem, sigdn: SIGDN) -> Option<String> {
    let pwstr = unsafe { item.GetDisplayName(sigdn) }.ok()?;
    let text = unsafe { pwstr.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(pwstr.0 as *const _)) };
    text.map(|s| s.trim().to_string())
}

fn launch_target(
    target: &AppLaunchTarget,
    run_as_admin: bool,
    target_monitor: isize,
) -> Result<()> {
    let verb = if run_as_admin { "runas" } else { "open" };
    let (file, dir) = match target {
        AppLaunchTarget::FilePath(p) => (
            p.to_string_lossy().into_owned(),
            p.parent().map(|d| d.to_string_lossy().into_owned()),
        ),
        AppLaunchTarget::AppsFolderAumid(a) => (format!("shell:AppsFolder\\{a}"), None),
    };
    shell_execute_on_monitor(LaunchOptions {
        verb,
        file: &file,
        args: None,
        dir: dir.as_deref(),
        target_monitor,
        follow_new_window: true,
    })
}

fn reveal_in_explorer(path: &Path, target_monitor: isize) -> Result<()> {
    let arg = format!("/select,\"{}\"", path.display());
    shell_execute_on_monitor(LaunchOptions {
        verb: "open",
        file: "explorer.exe",
        args: Some(&arg),
        dir: None,
        target_monitor,
        follow_new_window: true,
    })
    .with_context(|| path.display().to_string())
}

fn find_window_for_app(target: &AppLaunchTarget) -> Option<HWND> {
    let windows = OpenWindowsProvider::new().enumerate();
    let window = match target {
        AppLaunchTarget::FilePath(path) => {
            let exe = executable_path(path)?;
            windows
                .iter()
                .find(|w| matches_executable(&exe, w.exe_path.as_deref()))?
        }
        AppLaunchTarget::AppsFolderAumid(id) => windows
            .iter()
            .find(|w| process_app_id(w.pid).as_ref() == Some(id))?,
    };
    Some(HWND(window.hwnd as *mut _))
}

fn matches_executable(target: &str, image: Option<&str>) -> bool {
    image.is_some_and(|path| path.eq_ignore_ascii_case(target))
}

fn executable_path(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("exe") {
        return Some(path.to_str()?.to_owned());
    }
    if !ext.eq_ignore_ascii_case("lnk") {
        return None;
    }
    let wide: Vec<u16> = path.to_str()?.encode_utf16().chain([0]).collect();
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    // Drop both COM interfaces before balancing a successful CoInitializeEx.
    let resolved = (|| unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        persist.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let len = buf.iter().position(|&c| c == 0)?;
        String::from_utf16(&buf[..len]).ok()
    })();
    if initialized {
        unsafe { CoUninitialize() };
    }
    resolved.filter(|s| s.to_ascii_lowercase().ends_with(".exe"))
}

fn process_app_id(pid: u32) -> Option<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetApplicationUserModelId(process: HANDLE, length: *mut u32, id: *mut u16) -> u32;
    }
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    // The count includes the terminating NUL on success.
    let status = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let result = GetApplicationUserModelId(handle, &mut len, buf.as_mut_ptr());
        let _ = CloseHandle(handle);
        result
    };
    if status != 0 || len <= 1 {
        return None;
    }
    String::from_utf16(&buf[..len as usize - 1]).ok()
}

fn match_score(query: &str, name: &str, keywords: &[String]) -> Option<i64> {
    let lower = name.to_lowercase();
    if lower == query {
        return Some(1_000);
    }
    if lower.starts_with(query) {
        return Some(800);
    }
    if lower.contains(query) {
        return Some(600);
    }
    let mut h_chars = lower.chars();
    if query.chars().all(|nc| h_chars.any(|hc| hc == nc)) {
        return Some(400);
    }
    keywords.iter().any(|k| k.contains(query)).then_some(300)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executable_identity_requires_a_matching_image_path() {
        let exe = executable_path(Path::new(r"C:\Tools\Editor.exe")).unwrap();
        assert!(matches_executable(&exe, Some(r"c:\tools\EDITOR.EXE")));
        assert!(!matches_executable(&exe, Some(r"C:\Other\Editor.exe")));
        assert!(!matches_executable(&exe, Some(r"C:\Tools\Editor.exe.old")));
        assert!(!matches_executable(&exe, None));
        assert!(executable_path(Path::new("Editor.url")).is_none());
    }
}
