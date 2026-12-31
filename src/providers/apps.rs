use std::collections::HashSet;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, PROPERTYKEY};
use windows::Win32::Storage::EnhancedStorage::PKEY_Link_TargetParsingPath;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IBindCtx, IPersistFile, STGM_READ,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellItem2, IShellLinkW,
    KF_FLAG_DEFAULT, SHGetKnownFolderItem, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
    ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
    SW_MINIMIZE, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::{BOOL, GUID, Interface, PCWSTR, PWSTR};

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

/// `System.AppUserModel.HostEnvironment`, which the `windows` crate does not name.
const PKEY_HOST_ENVIRONMENT: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 14,
};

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
    pub can_run_as_admin: bool,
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
        // Empty queries show favorites regardless of where they sort alphabetically,
        // plus a bounded number of non-favorite entries.
        let favorite_ids: HashSet<&str> = if q.is_empty() {
            ctx.prefs.favorites.iter().map(String::as_str).collect()
        } else {
            HashSet::new()
        };
        let mut results = Vec::with_capacity(matches.len().min(limit));
        let mut non_favorite_count = 0usize;
        for (score, entry) in matches {
            let is_favorite = favorite_ids.contains(entry.id.as_str());
            if !is_favorite {
                if non_favorite_count >= limit {
                    continue;
                }
                non_favorite_count += 1;
            }
            let (icon, actions) = entry_icon_and_actions(entry);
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

fn entry_icon_and_actions(entry: &AppEntry) -> (IconSource, Vec<ActionItem>) {
    let mut actions = vec![ActionItem::new("open", "Open Application", "Enter")];
    if entry.can_run_as_admin {
        actions.push(ActionItem::new(
            "run_admin",
            "Run as Administrator",
            "Ctrl+Shift+Enter",
        ));
    }
    if matches!(entry.target, AppLaunchTarget::FilePath(_)) {
        actions.push(ActionItem::new("reveal", "Reveal in Explorer", "Ctrl+E"));
    }
    actions.push(ActionItem::new("copy_path", "Copy Path", "Ctrl+C"));
    (IconSource::ShellPath(entry.target.shell_path()), actions)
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
    enumerate_apps_folder(&mut apps, &mut seen);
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
            can_run_as_admin: true,
            keywords: vec![key],
        });
    }
}

fn is_skipped_shortcut(name: &str) -> bool {
    let lower = name.to_lowercase();
    if lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| word == "uninstall")
    {
        return true;
    }
    const SKIP: &[&str] = &[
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

fn enumerate_apps_folder(out: &mut Vec<AppEntry>, seen: &mut HashSet<String>) {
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
                let key = name.to_lowercase();
                if !seen.insert(key.clone()) {
                    continue;
                }
                out.push(AppEntry {
                    id: format!("app:uwp:{}", blake3::hash(aumid.as_bytes()).to_hex()),
                    keywords: vec![key, aumid.to_lowercase()],
                    name,
                    subtitle: String::new(),
                    target: AppLaunchTarget::AppsFolderAumid(aumid),
                    can_run_as_admin: shell_item_can_run_as_admin(&item),
                });
            }
        }
        Ok(())
    })();
    if should_uninit {
        unsafe { CoUninitialize() };
    }
}

unsafe fn shell_display_name(item: &IShellItem, sigdn: SIGDN) -> Option<String> {
    unsafe { take_shell_text(item.GetDisplayName(sigdn).ok()?) }
}

unsafe fn take_shell_text(pwstr: PWSTR) -> Option<String> {
    let text = unsafe { pwstr.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(pwstr.0 as *const _)) };
    text.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

unsafe fn shell_item_can_run_as_admin(item: &IShellItem) -> bool {
    let Ok(item) = item.cast::<IShellItem2>() else {
        return false;
    };
    let (host, link_target) = unsafe {
        (
            item.GetUInt32(&PKEY_HOST_ENVIRONMENT).unwrap_or_default(),
            item.GetString(&PKEY_Link_TargetParsingPath)
                .ok()
                .and_then(|text| take_shell_text(text)),
        )
    };
    can_run_as_admin(host, link_target.as_deref())
}

/// Follows what Windows offers in its own Start menu. `host` is 0 for classic programs, 1 for
/// sandboxed Store apps such as Calculator, and 2 for packaged desktop programs such as Terminal.
fn can_run_as_admin(host: u32, link_target: Option<&str>) -> bool {
    match host {
        // The app list also holds shortcuts to web pages, documents and folders.
        0 => link_target
            .and_then(|target| Path::new(target).extension()?.to_str())
            .is_some_and(|ext| ["exe", "msc"].iter().any(|e| ext.eq_ignore_ascii_case(e))),
        2 => true,
        _ => false,
    }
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
    let wide = crate::core::to_wide_null(path.to_str()?);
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

    #[test]
    fn admin_rights_follow_what_windows_offers() {
        // Packaged desktop programs such as Terminal, then sandboxed Store apps.
        assert!(can_run_as_admin(2, None));
        assert!(!can_run_as_admin(1, None));
        assert!(!can_run_as_admin(3, None));

        for target in [r"C:\Windows\system32\dfrgui.EXE", r"C:\Windows\secpol.msc"] {
            assert!(can_run_as_admin(0, Some(target)), "{target}");
        }
        for target in [
            "https://nodejs.org/",
            "steam://rungameid/1449850",
            r"C:\Tools\manual.pdf",
            r"C:\xampp\htdocs",
            "::{52205FD8-5DFB-447D-801A-D0B52F2E83E1}",
        ] {
            assert!(!can_run_as_admin(0, Some(target)), "{target}");
        }
        assert!(!can_run_as_admin(0, None));
    }

    #[test]
    fn run_as_admin_is_offered_for_packaged_apps_that_allow_it() {
        let ids = |target, can_run_as_admin| {
            let entry = AppEntry {
                id: "app:test".into(),
                name: "Test".into(),
                subtitle: String::new(),
                target,
                can_run_as_admin,
                keywords: vec![],
            };
            let (_, actions) = entry_icon_and_actions(&entry);
            actions.into_iter().map(|a| a.id).collect::<Vec<_>>()
        };
        let packaged = |id: &str| AppLaunchTarget::AppsFolderAumid(id.into());
        assert_eq!(
            ids(packaged("Terminal!App"), true),
            ["open", "run_admin", "copy_path"]
        );
        assert_eq!(
            ids(packaged("Calculator!App"), false),
            ["open", "copy_path"]
        );
        assert_eq!(
            ids(
                AppLaunchTarget::FilePath(r"C:\Tools\Editor.lnk".into()),
                true
            ),
            ["open", "run_admin", "reveal", "copy_path"]
        );
    }

    #[test]
    fn empty_query_keeps_favorite_apps_beyond_the_first_fifteen() {
        let entries: Vec<AppEntry> = (0..20)
            .map(|i| AppEntry {
                id: format!("app:{i:02}"),
                name: if i == 19 {
                    "Zeta App".to_string()
                } else {
                    format!("App {i:02}")
                },
                subtitle: String::new(),
                target: AppLaunchTarget::FilePath(PathBuf::from(format!(r"C:\Apps\App{i:02}.lnk"))),
                can_run_as_admin: false,
                keywords: vec![format!("app {i:02}")],
            })
            .collect();
        let provider = AppsProvider {
            entries: Arc::new(RwLock::new(entries)),
            refreshing: Arc::new(Mutex::new(())),
        };
        let mut prefs = crate::core::types::SearchPrefs::default();
        prefs.favorites.push("app:19".into());
        let ctx = QueryContext {
            raw_query: String::new(),
            query: String::new(),
            mode: ViewMode::Root,
            generation: 0,
            cancel_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            prefs,
        };

        let items = provider.query(&ctx);
        assert!(
            items.iter().any(|item| item.id == "app:19"),
            "favorite app outside the first 15 alphabetically must still be returned"
        );
        assert_eq!(items.len(), 16);
    }

    #[test]
    fn uninstaller_apps_are_not_skipped_as_uninstall_shortcuts() {
        for kept in [
            "RBU - Rust Bulk Uninstaller",
            "Revo Uninstaller",
            "Bulk Crap Uninstaller",
            "BCUninstaller",
        ] {
            assert!(!is_skipped_shortcut(kept), "expected {kept} to be kept");
        }
        for skipped in [
            "Uninstall",
            "Uninstall RBU - Rust Bulk Uninstaller",
            "RBU Uninstall",
            "Uninstall_RBU",
            "unins000",
            "README",
        ] {
            assert!(
                is_skipped_shortcut(skipped),
                "expected {skipped} to be skipped"
            );
        }
    }
}
