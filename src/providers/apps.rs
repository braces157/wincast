use std::collections::HashSet;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM};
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
    EnumChildWindows, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
    SW_MINIMIZE, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::{BOOL, Interface, PCWSTR};

use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext, ResultItem,
    ViewMode,
};
use crate::platform::launch::{LaunchOptions, shell_execute_on_monitor};
use crate::providers::Provider;
use crate::providers::files_search::reveal_path_in_explorer;
use crate::providers::windows_open::visible_window_identities;

const REFRESH_INTERVAL: Duration = Duration::from_secs(1800);
const MAX_START_MENU_DEPTH: usize = 16;

#[derive(Debug, Clone)]
pub enum AppLaunchTarget {
    FilePath(PathBuf),
    AppsFolderAumid(String),
}

impl AppLaunchTarget {
    fn shell_path(&self) -> String {
        match self {
            Self::FilePath(path) => path.to_string_lossy().into_owned(),
            Self::AppsFolderAumid(id) => format!(r"shell:AppsFolder\{id}"),
        }
    }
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
    refreshing: Arc<Mutex<()>>,
}

impl AppsProvider {
    pub fn new() -> Self {
        let provider = Self {
            entries: Default::default(),
            refreshing: Default::default(),
        };
        let refresh = provider.refresh_handle();
        let _ = std::thread::Builder::new()
            .name("wincast-apps-scan".into())
            .spawn(move || {
                loop {
                    refresh();
                    std::thread::sleep(REFRESH_INTERVAL);
                }
            });
        provider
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

fn refresh_entries(
    entries: &Arc<RwLock<Vec<AppEntry>>>,
    refreshing: &Arc<Mutex<()>>,
) -> Option<usize> {
    let _guard = match refreshing.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::WouldBlock) => return None,
        Err(std::sync::TryLockError::Poisoned(err)) => err.into_inner(),
    };
    let scanned = scan_all_apps();
    let len = scanned.len();
    if let Ok(mut guard) = entries.write() {
        let old = std::mem::replace(&mut *guard, scanned);
        drop(guard);
        drop(old);
    }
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
        let mut matches = Vec::new();
        for entry in guard.iter() {
            if ctx.is_cancelled() {
                return Vec::new();
            }
            if let Some(score) = match_score(&q, &entry.name, &entry.keywords) {
                matches.push((score, entry));
            }
        }
        matches.sort_by_key(|b| std::cmp::Reverse(b.0));
        let mut results = Vec::with_capacity(matches.len().min(limit));
        for (score, entry) in matches.into_iter().take(limit) {
            let (icon, actions) = entry_icon_and_actions(&entry.target);
            results.push(ResultItem {
                id: entry.id.clone(),
                provider_id: self.id(),
                title: entry.name.clone(),
                subtitle: entry.subtitle.clone(),
                badge: "Application".into(),
                icon,
                score,
                preview: PreviewContent::None,
                actions,
                keywords: entry.keywords.clone(),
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
            "" | "open" | "run_admin" => {
                launch_target(&entry.target, action_id == "run_admin", env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "reveal" => match &entry.target {
                AppLaunchTarget::FilePath(p) => {
                    reveal_path_in_explorer(p, env.target_monitor)?;
                    Ok(ExecOutcome::Hide)
                }
                AppLaunchTarget::AppsFolderAumid(_) => Ok(ExecOutcome::Toast(
                    "Store apps cannot be revealed in Explorer".into(),
                )),
            },
            "copy_path" => Ok(ExecOutcome::CopyAndToast {
                text: entry.target.shell_path(),
                toast: format!("Copied path for {}", entry.name),
            }),
            other => Err(anyhow!("Unknown apps action: {other}")),
        }
    }
}

fn entry_icon_and_actions(target: &AppLaunchTarget) -> (IconSource, Vec<ActionItem>) {
    let mut actions = vec![ActionItem::new("open", "Open Application", "Enter")];
    if matches!(target, AppLaunchTarget::FilePath(_)) {
        actions.extend([
            ActionItem::new("run_admin", "Run as Administrator", "Ctrl+Shift+Enter"),
            ActionItem::new("reveal", "Reveal in Explorer", "Ctrl+E"),
        ]);
    }
    actions.push(ActionItem::new("copy_path", "Copy Path", "Ctrl+C"));
    (IconSource::ShellPath(target.shell_path()), actions)
}

fn scan_all_apps() -> Vec<AppEntry> {
    let mut apps = Vec::new();
    let mut seen = HashSet::new();
    for var in ["ProgramData", "APPDATA"] {
        if let Ok(base) = std::env::var(var) {
            let root = PathBuf::from(base).join("Microsoft\\Windows\\Start Menu\\Programs");
            walk_start_menu(&root, &mut apps, &mut seen, 0);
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

fn walk_start_menu(dir: &Path, out: &mut Vec<AppEntry>, seen: &mut HashSet<String>, depth: usize) {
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
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            continue;
        }
        if metadata.is_dir() {
            walk_start_menu(&path, out, seen, depth + 1);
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
                if is_skipped_shortcut(&name) {
                    continue;
                }
                let Some(aumid) = shell_display_name(&item, SIGDN_PARENTRELATIVEPARSING) else {
                    continue;
                };
                apps.push(AppEntry {
                    id: format!("app:uwp:{}", blake3::hash(aumid.as_bytes()).to_hex()),
                    keywords: vec![name.to_lowercase(), aumid.to_lowercase()],
                    name,
                    subtitle: String::new(),
                    target: AppLaunchTarget::AppsFolderAumid(aumid),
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
    text.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn launch_target(
    target: &AppLaunchTarget,
    run_as_admin: bool,
    target_monitor: isize,
) -> Result<()> {
    let verb = if run_as_admin { "runas" } else { "open" };
    let dir = match target {
        AppLaunchTarget::FilePath(path) => path.parent().map(|p| p.to_string_lossy()),
        AppLaunchTarget::AppsFolderAumid(_) => None,
    };
    shell_execute_on_monitor(LaunchOptions {
        verb,
        file: &target.shell_path(),
        args: None,
        dir: dir.as_deref(),
        target_monitor,
        follow_new_window: true,
    })
}

fn find_window_for_app(target: &AppLaunchTarget) -> Option<HWND> {
    let windows = visible_window_identities();
    let window = match target {
        AppLaunchTarget::FilePath(path) => {
            let exe = executable_path(path)?;
            windows
                .iter()
                .find(|w| matches_executable(&exe, w.exe_path.as_deref()))?
        }
        AppLaunchTarget::AppsFolderAumid(id) => windows
            .iter()
            .find(|w| window_matches_aumid(HWND(w.hwnd as *mut _), w.pid, id))?,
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
        // Shortcuts with arguments (e.g. browser profiles or --app PWAs) share an
        // executable; don't collapse them onto an arbitrary running window.
        let mut args_buf = [0u16; 512];
        if link.GetArguments(&mut args_buf).is_ok() {
            let args_len = args_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(args_buf.len());
            if args_buf[..args_len]
                .iter()
                .any(|&c| !char::from_u32(u32::from(c)).is_some_and(char::is_whitespace))
            {
                return None;
            }
        }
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

fn window_matches_aumid(hwnd: HWND, owner_pid: u32, expected_aumid: &str) -> bool {
    if process_app_id(owner_pid).as_deref() == Some(expected_aumid) {
        return true;
    }
    hosted_uwp_pid(hwnd, owner_pid)
        .and_then(process_app_id)
        .as_deref()
        == Some(expected_aumid)
}

fn hosted_uwp_pid(hwnd: HWND, owner_pid: u32) -> Option<u32> {
    struct Search {
        owner_pid: u32,
        hosted_pid: Option<u32>,
    }
    unsafe extern "system" fn enum_child(child: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to `Search` on `hosted_uwp_pid`'s stack for the duration of `EnumChildWindows`.
        let state = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(child, Some(&mut pid)) };
        if pid == 0 || pid == state.owner_pid {
            return BOOL(1);
        }
        let mut class = [0u16; 64];
        let len = unsafe { GetClassNameW(child, &mut class) };
        if len > 0
            && String::from_utf16_lossy(&class[..len as usize]) == "Windows.UI.Core.CoreWindow"
        {
            state.hosted_pid = Some(pid);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut search = Search {
        owner_pid,
        hosted_pid: None,
    };
    unsafe {
        let _ = EnumChildWindows(
            Some(hwnd),
            Some(enum_child),
            LPARAM((&mut search as *mut Search) as isize),
        );
    }
    search.hosted_pid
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
    if query.is_empty() {
        return Some(100);
    }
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
