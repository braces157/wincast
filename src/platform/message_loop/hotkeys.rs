use super::bindings::Bindings;
use super::{
    DEFAULT_TOGGLE_HOTKEY_ID, PlatformEvent, WIN_TAP_HOTKEY_ID, WM_APP_HOTKEY_FALLBACK,
    WM_APP_HOTKEY_HELPER_EXITED,
};
use anyhow::{Context, Result, anyhow};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Read, Write};
use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId, SetThreadPriority,
    THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, SendInput, VIRTUAL_KEY,
    VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_PACKET, VK_RCONTROL, VK_RMENU, VK_RSHIFT,
    VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CallNextHookEx, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, KillTimer,
    LLKHF_ALTDOWN, LLKHF_EXTENDED, LLKHF_INJECTED, MSG, PM_NOREMOVE, PeekMessageW, PostMessageW,
    PostThreadMessageW, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_APP,
    WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
};

pub const HOTKEY_HELPER_FLAG: &str = "--hotkey-helper";

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const HOTKEY_MODIFIER_MASK: u32 = MOD_ALT.0 | MOD_CONTROL.0 | MOD_SHIFT.0 | MOD_WIN.0;
const HOTKEY_DEDUP_WINDOW: Duration = Duration::from_millis(120);
// Bare Win taps have no native WM_HOTKEY path, so only filter sub-25ms switch bounce
// rather than eating intentional fast Win -> Win open/close double-taps.
const WIN_TAP_BOUNCE_WINDOW: Duration = Duration::from_millis(25);
// Avoid trusting GetAsyncKeyState to prune a forwarded Win key that just went down in the hook
// callback (Windows updates async key state after WH_KEYBOARD_LL returns).
const WIN_STALE_PRUNE_GRACE: Duration = Duration::from_millis(100);
const HOOK_WATCHDOG_POLL_MS: u32 = 3_000;
const HOOK_HOTKEY_STALE_MS: u64 = 500;
const HELPER_FAST_CRASH_WINDOW: Duration = Duration::from_secs(5);
const MAX_RAPID_HELPER_RESTARTS: u32 = 2;
const WM_HOOK_SYNC_BINDINGS: u32 = WM_APP + 10;
const WM_HOOK_REINSTALL: u32 = WM_APP + 11;
const WM_HOOK_CHECK_STALE: u32 = WM_APP + 12;

static LAST_HOOK_EVENT_TICK_MS: AtomicU64 = AtomicU64::new(0);
static NEXT_HELPER_GENERATION: AtomicUsize = AtomicUsize::new(1);
// Unassigned Start-menu mask VK injected by other hooks (e.g. AutoHotkey / MotionWM).
const FOREIGN_START_MASK_VK: u32 = 0xE8;
// Distinct from 0 and other hooks' tags so we pass through only our own SendInput replays.
pub(crate) const WINCAST_INJECTED_TAG: usize = 0x5749_4E43;

#[derive(Default)]
struct DedupTables {
    /// Timestamps recorded by the hook callback before posting `WM_APP_HOTKEY_FALLBACK`.
    hook_emitted: HashMap<i32, Instant>,
    /// Timestamps recorded on receipt in `wnd_proc` (`WM_HOTKEY` or `WM_APP_HOTKEY_FALLBACK`).
    delivered: HashMap<i32, Instant>,
}

// Serializes native WM_HOTKEY and low-level fallback delivery against one dedup table while
// keeping hook-side emission records separate from receipt-side delivery records so an
// in-process fallback never rejects itself and a stalled UI thread never double-delivers.
#[derive(Default)]
pub(super) struct SharedHotkeyDedup(Mutex<DedupTables>);

impl SharedHotkeyDedup {
    pub(super) fn recent(&self, id: i32, now: Instant) -> bool {
        self.recent_within(id, now, HOTKEY_DEDUP_WINDOW)
    }

    pub(super) fn recent_within(&self, id: i32, now: Instant, window: Duration) -> bool {
        let tables = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let is_recent = |map: &HashMap<i32, Instant>| {
            map.get(&id)
                .is_some_and(|at| now.saturating_duration_since(*at) < window)
        };
        is_recent(&tables.hook_emitted) || is_recent(&tables.delivered)
    }

    pub(super) fn record(&self, id: i32, now: Instant) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .hook_emitted
            .insert(id, now);
    }

    pub(super) fn accept_delivered_within(&self, id: i32, now: Instant, window: Duration) -> bool {
        let mut tables = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if tables
            .delivered
            .get(&id)
            .is_some_and(|at| now.saturating_duration_since(*at) < window)
        {
            return false;
        }
        tables.delivered.insert(id, now);
        true
    }

    pub(super) fn accept_native(&self, id: i32, now: Instant) -> bool {
        self.accept_delivered_within(id, now, HOTKEY_DEDUP_WINDOW)
    }

    pub(super) fn accept_fallback(&self, id: i32, now: Instant) -> bool {
        // Bare Win taps have no native WM_HOTKEY path and already passed the hook's
        // source-timestamp 25ms bounce filter, so never re-filter them on receipt.
        if id == WIN_TAP_HOTKEY_ID {
            return true;
        }
        self.accept_delivered_within(id, now, HOTKEY_DEDUP_WINDOW)
    }
}

#[derive(Default)]
pub(super) struct LowLevelHotkeyState {
    pub(super) hwnd: HWND,
    pub(super) target_pid: u32,
    pub(super) bindings: Bindings,
    pub(super) held_vks: HashSet<u32>,
    pub(super) swallowed_fallback_vks: HashSet<u32>,
    pub(super) dedup: Arc<SharedHotkeyDedup>,
    pub(super) win_tap: WinTapState,
}

const WIN_BIT_LEFT: u8 = 1 << 0;
const WIN_BIT_RIGHT: u8 = 1 << 1;

fn win_bit(vk: u32) -> u8 {
    if vk == u32::from(VK_LWIN.0) {
        WIN_BIT_LEFT
    } else if vk == u32::from(VK_RWIN.0) {
        WIN_BIT_RIGHT
    } else {
        0
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WinTapState {
    /// Physical Win keys held whose `Win DOWN` was swallowed (never delivered to win32k).
    pending_mask: u8,
    /// Physical Win keys held whose `Win DOWN` was replayed into win32k for a chord.
    forwarded_mask: u8,
    /// First Win VK pressed in the active gesture, replayed if a chord begins.
    primary_vk: u32,
    /// True if both LWin and RWin were held during the gesture.
    dual_win: bool,
    /// True when another key/modifier was pressed or held during this Win gesture, a foreign
    /// Start mask arrived, a Wincast-owned Win+* fallback matched, or chord replay failed.
    suppress_toggle: bool,
    last_win_down: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WinPressOutcome {
    Swallow,
    Pass,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WinReleaseOutcome {
    Pass,
    Swallow,
    BareToggle,
}

impl WinTapState {
    #[cfg(test)]
    pub(super) fn is_idle(self) -> bool {
        self.pending_mask == 0 && self.forwarded_mask == 0
    }

    fn clear_active(&mut self) {
        self.pending_mask = 0;
        self.forwarded_mask = 0;
        self.primary_vk = 0;
        self.dual_win = false;
        self.suppress_toggle = false;
        self.last_win_down = None;
    }

    fn reset_if_empty(&mut self) {
        if self.pending_mask == 0 && self.forwarded_mask == 0 {
            self.clear_active();
        }
    }

    fn prune_stale_forwarded(&mut self, held: &HashSet<u32>) {
        if (self.forwarded_mask & WIN_BIT_LEFT) != 0 && !held.contains(&u32::from(VK_LWIN.0)) {
            self.forwarded_mask &= !WIN_BIT_LEFT;
        }
        if (self.forwarded_mask & WIN_BIT_RIGHT) != 0 && !held.contains(&u32::from(VK_RWIN.0)) {
            self.forwarded_mask &= !WIN_BIT_RIGHT;
        }
        self.reset_if_empty();
    }

    fn press(&mut self, vk: u32, held: &HashSet<u32>, now: Instant) -> WinPressOutcome {
        let bit = win_bit(vk);
        if bit == 0 {
            return WinPressOutcome::Pass;
        }
        self.prune_stale_forwarded(held);

        if (self.pending_mask & bit) != 0 {
            // Key auto-repeat for an already-swallowed Win key.
            self.last_win_down = Some(now);
            return WinPressOutcome::Swallow;
        }
        if (self.forwarded_mask & bit) != 0 {
            // Key auto-repeat for an already-forwarded Win key.
            self.last_win_down = Some(now);
            return WinPressOutcome::Pass;
        }
        if self.pending_mask != 0 || self.forwarded_mask != 0 {
            // Second Win key pressed while the other Win key is still down.
            self.pending_mask |= bit;
            self.dual_win = true;
            self.last_win_down = Some(now);
            return WinPressOutcome::Swallow;
        }
        self.pending_mask = bit;
        self.primary_vk = vk;
        self.dual_win = false;
        self.suppress_toggle = !held.is_empty();
        self.last_win_down = Some(now);
        WinPressOutcome::Swallow
    }

    fn promote_pending_to_forwarded(&mut self) -> Option<u32> {
        if self.pending_mask == 0 {
            return None;
        }
        let win_vk = if self.primary_vk != 0 && (self.pending_mask & win_bit(self.primary_vk)) != 0
        {
            self.primary_vk
        } else if (self.pending_mask & WIN_BIT_LEFT) != 0 {
            u32::from(VK_LWIN.0)
        } else {
            u32::from(VK_RWIN.0)
        };
        let bit = win_bit(win_vk);
        self.pending_mask &= !bit;
        self.forwarded_mask |= bit;
        self.primary_vk = win_vk;
        Some(win_vk)
    }

    fn revert_failed_replay(&mut self, win_vk: u32) {
        let bit = win_bit(win_vk);
        if (self.forwarded_mask & bit) != 0 {
            self.forwarded_mask &= !bit;
            self.pending_mask |= bit;
        }
        self.suppress_toggle = true;
    }

    fn release(&mut self, vk: u32, injected: bool) -> WinReleaseOutcome {
        let bit = win_bit(vk);
        if bit == 0 {
            return WinReleaseOutcome::Pass;
        }
        if (self.pending_mask & bit) != 0 {
            let was_suppressed = self.suppress_toggle || self.dual_win;
            self.pending_mask &= !bit;
            self.reset_if_empty();
            return if injected {
                WinReleaseOutcome::Pass
            } else if !was_suppressed {
                WinReleaseOutcome::BareToggle
            } else {
                WinReleaseOutcome::Swallow
            };
        }
        if (self.forwarded_mask & bit) != 0 {
            self.forwarded_mask &= !bit;
            self.reset_if_empty();
            return WinReleaseOutcome::Pass;
        }
        WinReleaseOutcome::Pass
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum HookAction {
    Pass,
    /// Swallow physical Win DOWN, auto-repeat, or suppressed pending Win UP with zero SendInput.
    Swallow,
    /// Bare Win tap completed: swallow physical Win UP (zero SendInput) and toggle Wincast.
    BareWinTap {
        hwnd: HWND,
        should_deliver: bool,
    },
    /// First non-modifier chord key went DOWN while Win was swallowed: atomically replay
    /// `[Win DOWN, key DOWN]` via SendInput so Windows shortcuts and window managers see the chord
    /// without racing ahead-of-key modifiers like Alt/Shift/Ctrl in Win+Alt+W or Win+Shift+S.
    ReplayWinChord {
        win_vk: u32,
        key_vk: u32,
        key_scan: u16,
        key_extended: bool,
    },
    PostFallbacks {
        hwnd: HWND,
        ids: Vec<i32>,
        swallow_key: bool,
    },
}

thread_local! {
    pub(super) static LOW_LEVEL_HOTKEY_STATE: std::cell::RefCell<Option<LowLevelHotkeyState>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn format_bindings_line(bindings: &Bindings) -> String {
    let mut entries: Vec<(i32, u32, u32)> = bindings
        .iter()
        .map(|(&id, &(mods, vk))| (id, mods, vk))
        .collect();
    entries.sort_unstable_by_key(|&(id, _, _)| id);
    if entries.is_empty() {
        return "BIND\n".to_string();
    }
    let body = entries
        .into_iter()
        .map(|(id, mods, vk)| format!("{id}:{mods}:{vk}"))
        .collect::<Vec<_>>()
        .join(",");
    format!("BIND {body}\n")
}

pub(super) fn parse_bindings_line(line: &str) -> Option<Bindings> {
    let trimmed = line.trim();
    if trimmed == "BIND" {
        return Some(Bindings::new());
    }
    let body = trimmed.strip_prefix("BIND ")?;
    let mut bindings = Bindings::new();
    for item in body.split(',').filter(|part| !part.is_empty()) {
        let mut parts = item.split(':');
        let id = parts.next()?.parse::<i32>().ok()?;
        let mods = parts.next()?.parse::<u32>().ok()?;
        let vk = parts.next()?.parse::<u32>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        bindings.insert(id, (mods, vk));
    }
    Some(bindings)
}

/// Hosts the `WH_KEYBOARD_LL` hook in a lightweight child process (`wincast --hotkey-helper`)
/// separate from the Slint/winit launcher window. On Windows 11 26H2 (Build 26300), `win32k`
/// can skip a process's own `WH_KEYBOARD_LL` hook while that same process's window owns focus,
/// causing a second `Win` tap while Wincast is open to bypass the hook and pop Start Menu.
struct HelperProcess {
    generation: usize,
    hwnd_raw: isize,
    child: Child,
    stdin: Option<ChildStdin>,
    last_bindings: Bindings,
    spawned_at: Instant,
    stopping: Arc<AtomicBool>,
    exit_watcher: Option<std::thread::JoinHandle<()>>,
}

impl HelperProcess {
    fn spawn(hwnd: HWND, bindings: &Bindings) -> Result<Self> {
        let exe = std::env::current_exe().context("resolve wincast executable")?;
        let hwnd_raw = hwnd.0 as isize;
        let parent_pid = unsafe { GetCurrentProcessId() };
        let generation = NEXT_HELPER_GENERATION.fetch_add(1, Ordering::Relaxed);
        let mut child = Command::new(exe)
            .arg(HOTKEY_HELPER_FLAG)
            .arg(hwnd_raw.to_string())
            .arg(parent_pid.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .context("spawn hotkey helper")?;
        let mut stdin = child.stdin.take().ok_or_else(|| anyhow!("missing stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("missing stdout"))?;

        let mut ready_line = String::new();
        let mut reader = BufReader::new(stdout);
        let bytes = reader.read_line(&mut ready_line).unwrap_or(0);
        if bytes == 0 || ready_line.trim() != "READY" {
            drop(reader);
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("hotkey helper exited before ready"));
        }

        let bind_cmd = format_bindings_line(bindings);
        if stdin.write_all(bind_cmd.as_bytes()).is_err() || stdin.flush().is_err() {
            drop(reader);
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("hotkey helper failed initial binding sync"));
        }

        let stopping = Arc::new(AtomicBool::new(false));
        let watch_stopping = Arc::clone(&stopping);
        let exit_watcher = std::thread::Builder::new()
            .name("wincast-hotkey-helper-watch".to_string())
            .spawn(move || {
                let mut buf = [0u8; 16];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
                if !watch_stopping.load(Ordering::Acquire) {
                    let target = HWND(hwnd_raw as *mut c_void);
                    // SAFETY: The target message window outlives HelperProcess; Drop sets
                    // `stopping` and joins this thread before the window is destroyed.
                    let _ = unsafe {
                        PostMessageW(
                            Some(target),
                            WM_APP_HOTKEY_HELPER_EXITED,
                            WPARAM(generation),
                            LPARAM(0),
                        )
                    };
                }
            })
            .ok();

        Ok(Self {
            generation,
            hwnd_raw,
            child,
            stdin: Some(stdin),
            last_bindings: bindings.clone(),
            spawned_at: Instant::now(),
            stopping,
            exit_watcher,
        })
    }

    fn is_exited(&mut self) -> bool {
        self.child.try_wait().ok().flatten().is_some()
    }

    fn send_line(&mut self, line: &str) -> bool {
        if self.is_exited() {
            return false;
        }
        let Some(stdin) = self.stdin.as_mut() else {
            return false;
        };
        stdin.write_all(line.as_bytes()).is_ok() && stdin.flush().is_ok()
    }

    fn stop_child(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(mut stdin) = self.stdin.take() {
            let _ = stdin.write_all(b"QUIT\n");
            let _ = stdin.flush();
        }
        let deadline = Instant::now() + Duration::from_millis(250);
        let mut exited = false;
        while Instant::now() < deadline {
            if self.is_exited() {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if !exited {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(watcher) = self.exit_watcher.take()
            && watcher.thread().id() != std::thread::current().id()
        {
            let _ = watcher.join();
        }
    }
}

impl Drop for HelperProcess {
    fn drop(&mut self) {
        self.stop_child();
    }
}

struct InProcessHook {
    thread_id: u32,
    join: Option<std::thread::JoinHandle<()>>,
    pending_bindings: Arc<Mutex<Option<Bindings>>>,
}

impl InProcessHook {
    fn install(hwnd: HWND, dedup: Arc<SharedHotkeyDedup>, bindings: &Bindings) -> Option<Self> {
        let pending_bindings = Arc::new(Mutex::new(Some(bindings.clone())));
        let (ready_tx, ready_rx) = mpsc::channel::<Option<u32>>();
        let th_pending = Arc::clone(&pending_bindings);
        let hwnd_raw = hwnd.0 as isize;
        let join = match std::thread::Builder::new()
            .name("wincast-hotkey-hook".to_string())
            .spawn(move || {
                // SAFETY: The message window is created before the hook and outlives it;
                // the raw handle value is only used to post messages back to that window.
                let hwnd = HWND(hwnd_raw as *mut c_void);
                run_hook_loop(hwnd, 0, dedup, th_pending, move |tid| {
                    ready_tx.send(tid).is_ok()
                });
            }) {
            Ok(join) => join,
            Err(err) => {
                eprintln!("Low-level hotkey hook thread unavailable: {err}");
                return None;
            }
        };
        match ready_rx.recv() {
            Ok(Some(thread_id)) => Some(Self {
                thread_id,
                join: Some(join),
                pending_bindings,
            }),
            Ok(None) => {
                let _ = join.join();
                None
            }
            Err(err) => {
                let _ = join.join();
                eprintln!("Low-level hotkey hook exited before ready: {err}");
                None
            }
        }
    }

    fn sync_bindings(&self, bindings: &Bindings) {
        *self
            .pending_bindings
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(bindings.clone());
        let _ = unsafe {
            PostThreadMessageW(self.thread_id, WM_HOOK_SYNC_BINDINGS, WPARAM(0), LPARAM(0))
        };
    }

    fn reinstall(&self) {
        let _ =
            unsafe { PostThreadMessageW(self.thread_id, WM_HOOK_REINSTALL, WPARAM(0), LPARAM(0)) };
    }
}

impl Drop for InProcessHook {
    fn drop(&mut self) {
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(join) = self.join.take()
            && join.thread().id() != std::thread::current().id()
        {
            let _ = join.join();
        }
    }
}

enum HookBackend {
    Helper(HelperProcess),
    InProcess(InProcessHook),
}

struct HookBackendState {
    backend: HookBackend,
    rapid_restarts: u32,
}

pub(super) fn should_attempt_helper_respawn(rapid_crash: bool, rapid_restarts: &mut u32) -> bool {
    if rapid_crash {
        *rapid_restarts = rapid_restarts.saturating_add(1);
    } else {
        *rapid_restarts = 0;
    }
    *rapid_restarts < MAX_RAPID_HELPER_RESTARTS
}

pub(super) fn should_reinstall_on_stale_check(
    hook_missing: bool,
    now_ms: u64,
    last_hook_ms: u64,
) -> bool {
    hook_missing || now_ms.saturating_sub(last_hook_ms) > HOOK_HOTKEY_STALE_MS
}

pub(super) struct LowLevelHotkeyHook {
    state: Mutex<HookBackendState>,
    dedup: Arc<SharedHotkeyDedup>,
}

impl LowLevelHotkeyHook {
    pub(super) fn install(hwnd: HWND, bindings: &Bindings) -> Option<Self> {
        let dedup = Arc::new(SharedHotkeyDedup::default());
        match HelperProcess::spawn(hwnd, bindings) {
            Ok(helper) => Some(Self {
                state: Mutex::new(HookBackendState {
                    backend: HookBackend::Helper(helper),
                    rapid_restarts: 0,
                }),
                dedup,
            }),
            Err(err) => {
                eprintln!("Hotkey helper unavailable ({err}); falling back to in-process hook");
                let in_proc = InProcessHook::install(hwnd, Arc::clone(&dedup), bindings)?;
                Some(Self {
                    state: Mutex::new(HookBackendState {
                        backend: HookBackend::InProcess(in_proc),
                        rapid_restarts: 0,
                    }),
                    dedup,
                })
            }
        }
    }

    fn recover_helper_locked(state: &mut HookBackendState, dedup: &Arc<SharedHotkeyDedup>) {
        let (hwnd, bindings, rapid_crash) = match &mut state.backend {
            HookBackend::Helper(helper) => {
                let rapid = helper.spawned_at.elapsed() < HELPER_FAST_CRASH_WINDOW;
                let hwnd = HWND(helper.hwnd_raw as *mut c_void);
                let bindings = helper.last_bindings.clone();
                helper.stop_child();
                (hwnd, bindings, rapid)
            }
            HookBackend::InProcess(_) => return,
        };

        if should_attempt_helper_respawn(rapid_crash, &mut state.rapid_restarts) {
            match HelperProcess::spawn(hwnd, &bindings) {
                Ok(replacement) => {
                    state.backend = HookBackend::Helper(replacement);
                    return;
                }
                Err(err) => {
                    eprintln!(
                        "Hotkey helper restart unavailable ({err}); falling back to in-process hook"
                    );
                }
            }
        } else {
            eprintln!("Hotkey helper exited repeatedly; falling back to in-process hook");
        }

        if let Some(in_proc) = InProcessHook::install(hwnd, Arc::clone(dedup), &bindings) {
            state.backend = HookBackend::InProcess(in_proc);
        }
    }

    pub(super) fn sync_bindings(&self, bindings: &Bindings) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let needs_recovery = match &mut guard.backend {
            HookBackend::Helper(helper) => {
                helper.last_bindings = bindings.clone();
                let line = format_bindings_line(bindings);
                !helper.send_line(&line)
            }
            HookBackend::InProcess(hook) => {
                hook.sync_bindings(bindings);
                false
            }
        };
        if needs_recovery {
            Self::recover_helper_locked(&mut guard, &self.dedup);
        }
    }

    pub(super) fn reinstall(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let needs_recovery = match &mut guard.backend {
            HookBackend::Helper(helper) => !helper.send_line("REINSTALL\n"),
            HookBackend::InProcess(hook) => {
                hook.reinstall();
                false
            }
        };
        if needs_recovery {
            Self::recover_helper_locked(&mut guard, &self.dedup);
        }
    }

    /// Recovers when the active hotkey helper's stdout closes unexpectedly while idle.
    /// Matching by generation ignores stale notifications from an already-replaced helper
    /// without racing Windows' handle-close-before-process-signal termination order.
    pub(super) fn handle_helper_exit(&self, generation: usize) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let matches_active = match &guard.backend {
            HookBackend::Helper(helper) => helper.generation == generation,
            HookBackend::InProcess(_) => false,
        };
        if matches_active {
            Self::recover_helper_locked(&mut guard, &self.dedup);
        }
    }

    /// Ensures the hook backend is alive and its `WH_KEYBOARD_LL` callback has not been
    /// silently evicted by Windows when a native `WM_HOTKEY` fires.
    pub(super) fn ensure_alive_after_hotkey(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let needs_recovery = match &mut guard.backend {
            HookBackend::Helper(helper) => !helper.send_line("CHECK\n"),
            HookBackend::InProcess(hook) => {
                let now_ms = unsafe { GetTickCount64() };
                let last_hook = LAST_HOOK_EVENT_TICK_MS.load(Ordering::Relaxed);
                if should_reinstall_on_stale_check(false, now_ms, last_hook) {
                    hook.reinstall();
                }
                false
            }
        };
        if needs_recovery {
            Self::recover_helper_locked(&mut guard, &self.dedup);
        }
    }

    pub(super) fn accept_native_hotkey(&self, id: i32, now: Instant) -> bool {
        self.dedup.accept_native(id, now)
    }

    pub(super) fn accept_fallback_hotkey(&self, id: i32, now: Instant) -> bool {
        self.dedup.accept_fallback(id, now)
    }
}

/// Entry point for `wincast --hotkey-helper <hwnd_isize> <parent_pid>`.
pub fn run_hotkey_helper() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let idx = args
        .iter()
        .position(|a| a == HOTKEY_HELPER_FLAG)
        .ok_or_else(|| anyhow!("missing {HOTKEY_HELPER_FLAG}"))?;
    let hwnd_raw = args
        .get(idx + 1)
        .ok_or_else(|| anyhow!("missing target hwnd"))?
        .parse::<isize>()
        .context("parse target hwnd")?;
    let parent_pid = args
        .get(idx + 2)
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    if hwnd_raw == 0 {
        return Err(anyhow!("target hwnd must be non-zero"));
    }

    let hwnd = HWND(hwnd_raw as *mut c_void);
    let dedup = Arc::new(SharedHotkeyDedup::default());
    let pending_bindings = Arc::new(Mutex::new(Some(Bindings::new())));
    let watcher_pending = Arc::clone(&pending_bindings);

    run_hook_loop(
        hwnd,
        parent_pid,
        dedup,
        pending_bindings,
        move |ready_tid| {
            let Some(hook_tid) = ready_tid else {
                return false;
            };
            let _ = std::thread::Builder::new()
                .name("wincast-hotkey-helper-ipc".to_string())
                .spawn(move || {
                    let stdin = std::io::stdin();
                    let mut reader = BufReader::new(stdin.lock());
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => {
                                // Parent closed stdin or exited: tear down the hook immediately.
                                let _ = unsafe {
                                    PostThreadMessageW(hook_tid, WM_QUIT, WPARAM(0), LPARAM(0))
                                };
                                break;
                            }
                            Ok(_) => {
                                let cmd = line.trim();
                                if cmd == "QUIT" {
                                    let _ = unsafe {
                                        PostThreadMessageW(hook_tid, WM_QUIT, WPARAM(0), LPARAM(0))
                                    };
                                    break;
                                } else if cmd == "REINSTALL" {
                                    let _ = unsafe {
                                        PostThreadMessageW(
                                            hook_tid,
                                            WM_HOOK_REINSTALL,
                                            WPARAM(0),
                                            LPARAM(0),
                                        )
                                    };
                                } else if cmd == "CHECK" {
                                    let _ = unsafe {
                                        PostThreadMessageW(
                                            hook_tid,
                                            WM_HOOK_CHECK_STALE,
                                            WPARAM(0),
                                            LPARAM(0),
                                        )
                                    };
                                } else if let Some(bindings) = parse_bindings_line(cmd) {
                                    *watcher_pending.lock().unwrap_or_else(|e| e.into_inner()) =
                                        Some(bindings);
                                    let _ = unsafe {
                                        PostThreadMessageW(
                                            hook_tid,
                                            WM_HOOK_SYNC_BINDINGS,
                                            WPARAM(0),
                                            LPARAM(0),
                                        )
                                    };
                                }
                            }
                        }
                    }
                });

            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "READY").is_ok() && stdout.flush().is_ok()
        },
    );
    Ok(())
}

/// Only retry installing on timer ticks when the hook handle itself is missing.
/// Do NOT poll `GetLastInputInfo()` (which counts mouse movement and would otherwise
/// unhook/reinstall `WH_KEYBOARD_LL` every 10s while reading/scrolling with the mouse);
/// Explorer restarts (`TaskbarCreated`), sleep/wake (`WM_POWERBROADCAST`), and
/// `ensure_alive_after_hotkey` already handle recovery.
pub(super) fn should_watchdog_reinstall(hook_missing: bool) -> bool {
    hook_missing
}

fn current_module_instance() -> Option<HINSTANCE> {
    unsafe { GetModuleHandleW(None) }.ok().map(HINSTANCE::from)
}

fn reinstall_ll_hook(hook: &mut HHOOK, preserve_swallowed_fallbacks: bool) {
    let old = *hook;
    // Install the replacement hook before unhooking the old one so there is zero unhooked gap.
    match unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(low_level_hotkey_proc),
            current_module_instance(),
            0,
        )
    } {
        Ok(new_hook) => {
            *hook = new_hook;
            if !old.0.is_null() {
                let _ = unsafe { UnhookWindowsHookEx(old) };
            }
        }
        Err(err) => {
            eprintln!("Low-level hotkey fallback reinstall failed: {err}");
            if !old.0.is_null() {
                let _ = unsafe { UnhookWindowsHookEx(old) };
            }
            *hook = HHOOK(std::ptr::null_mut());
        }
    }
    LOW_LEVEL_HOTKEY_STATE.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut()
            && let Some(state) = guard.as_mut()
        {
            state.reset_after_reinstall(preserve_swallowed_fallbacks);
        }
    });
}

fn update_retry_timer(hook: &HHOOK, retry_timer: &mut usize) {
    if should_watchdog_reinstall(hook.0.is_null()) && *retry_timer == 0 {
        *retry_timer = unsafe { SetTimer(None, 0, HOOK_WATCHDOG_POLL_MS, None) };
    } else if !hook.0.is_null() && *retry_timer != 0 {
        let _ = unsafe { KillTimer(None, *retry_timer) };
        *retry_timer = 0;
    }
}

fn run_hook_loop(
    hwnd: HWND,
    target_pid: u32,
    dedup: Arc<SharedHotkeyDedup>,
    pending_bindings: Arc<Mutex<Option<Bindings>>>,
    on_ready: impl FnOnce(Option<u32>) -> bool,
) {
    // Keep this dedicated hook thread above normal CPU priority so load spikes do not
    // push WH_KEYBOARD_LL callbacks past Windows' ~300ms LowLevelHooksTimeout.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }

    // Force creation of this thread's message queue before publishing its id so
    // PostThreadMessageW cannot race queue creation.
    let mut msg = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
    let thread_id = unsafe { GetCurrentThreadId() };
    LAST_HOOK_EVENT_TICK_MS.store(unsafe { GetTickCount64() }, Ordering::Relaxed);

    let initial = pending_bindings
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default();
    LOW_LEVEL_HOTKEY_STATE.with(|slot| {
        *slot.borrow_mut() = Some(LowLevelHotkeyState {
            hwnd,
            target_pid,
            bindings: initial,
            dedup,
            ..Default::default()
        });
    });

    // SAFETY: Installs a process-wide low-level keyboard hook on this dedicated
    // thread, which pumps messages via canonical GetMessageW for the lifetime of the hook.
    let mut hook = match unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(low_level_hotkey_proc),
            current_module_instance(),
            0,
        )
    } {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!("Low-level hotkey fallback unavailable: {err}");
            LOW_LEVEL_HOTKEY_STATE.with(|slot| *slot.borrow_mut() = None);
            let _ = on_ready(None);
            return;
        }
    };
    if !on_ready(Some(thread_id)) {
        let _ = unsafe { UnhookWindowsHookEx(hook) };
        LOW_LEVEL_HOTKEY_STATE.with(|slot| *slot.borrow_mut() = None);
        return;
    }

    let mut retry_timer: usize = 0;
    loop {
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if got <= 0 {
            break;
        }
        match msg.message {
            WM_HOOK_SYNC_BINDINGS => {
                let updated = pending_bindings
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                if let Some(bindings) = updated {
                    LOW_LEVEL_HOTKEY_STATE.with(|slot| {
                        if let Some(state) = slot.borrow_mut().as_mut() {
                            state.bindings = bindings;
                        }
                    });
                }
            }
            WM_HOOK_REINSTALL => {
                reinstall_ll_hook(&mut hook, false);
                update_retry_timer(&hook, &mut retry_timer);
            }
            WM_HOOK_CHECK_STALE => {
                let now_ms = unsafe { GetTickCount64() };
                let last_hook = LAST_HOOK_EVENT_TICK_MS.load(Ordering::Relaxed);
                if should_reinstall_on_stale_check(hook.0.is_null(), now_ms, last_hook) {
                    reinstall_ll_hook(&mut hook, true);
                    update_retry_timer(&hook, &mut retry_timer);
                }
            }
            WM_TIMER if retry_timer != 0 && msg.wParam.0 == retry_timer => {
                if should_watchdog_reinstall(hook.0.is_null()) {
                    reinstall_ll_hook(&mut hook, false);
                }
                if !hook.0.is_null() {
                    let _ = unsafe { KillTimer(None, retry_timer) };
                    retry_timer = 0;
                }
            }
            _ => {}
        }
    }

    if retry_timer != 0 {
        let _ = unsafe { KillTimer(None, retry_timer) };
    }
    if !hook.0.is_null() {
        let _ = unsafe { UnhookWindowsHookEx(hook) };
    }
    LOW_LEVEL_HOTKEY_STATE.with(|slot| *slot.borrow_mut() = None);
}

fn modifier_is_down(held_vks: &HashSet<u32>, generic: u16, left: u16, right: u16) -> bool {
    held_vks.contains(&u32::from(generic))
        || held_vks.contains(&u32::from(left))
        || held_vks.contains(&u32::from(right))
}

pub(super) fn is_trackable_vk(vk: u32) -> bool {
    // Reject 0x00 (Windows GetAsyncKeyState(0) permanently returns -32768), VK_PACKET (0xE7,
    // used by IMEs like EVKey for synthetic Unicode input), and >= 0xFF non-key sentinels.
    (1..=0xFE).contains(&vk) && vk != u32::from(VK_PACKET.0)
}

fn is_win_vk(vk: u32) -> bool {
    vk == u32::from(VK_LWIN.0) || vk == u32::from(VK_RWIN.0)
}

fn is_modifier_vk(vk: u32) -> bool {
    matches!(vk, 0x10..=0x12)
        || vk == u32::from(VK_LSHIFT.0)
        || vk == u32::from(VK_RSHIFT.0)
        || vk == u32::from(VK_LCONTROL.0)
        || vk == u32::from(VK_RCONTROL.0)
        || vk == u32::from(VK_LMENU.0)
        || vk == u32::from(VK_RMENU.0)
        || is_win_vk(vk)
}

fn is_key_physically_down(vk: u32) -> bool {
    is_trackable_vk(vk) && unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

fn win_scan_code(vk: u32) -> u16 {
    if vk == u32::from(VK_LWIN.0) {
        0x5B
    } else if vk == u32::from(VK_RWIN.0) {
        0x5C
    } else {
        vk as u16
    }
}

pub(super) fn build_win_chord_replay_inputs(
    win_vk: u32,
    key_vk: u32,
    key_scan: u16,
    key_extended: bool,
) -> [INPUT; 2] {
    let key = |w_vk: u16, w_scan: u16, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(w_vk),
                wScan: w_scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: WINCAST_INJECTED_TAG,
            },
        },
    };
    let key_flags = if key_extended {
        KEYEVENTF_EXTENDEDKEY
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    [
        key(win_vk as u16, win_scan_code(win_vk), KEYEVENTF_EXTENDEDKEY),
        key(key_vk as u16, key_scan, key_flags),
    ]
}

fn send_win_chord_replay(win_vk: u32, key_vk: u32, key_scan: u16, key_extended: bool) -> usize {
    let inputs = build_win_chord_replay_inputs(win_vk, key_vk, key_scan, key_extended);
    // SAFETY: `inputs` is a fully initialized keyboard input batch alive for the synchronous call.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) as usize }
}

pub(super) fn fallback_modifiers_match(required: u32, flags: u32, held_vks: &HashSet<u32>) -> bool {
    let required = required & HOTKEY_MODIFIER_MASK;
    // Keep modifier state from the same low-level stream as the trigger key. Reading
    // GetAsyncKeyState here races the foreground thread and can report modifiers as
    // up while an elevated window such as Task Manager owns focus.
    let alt_down =
        (flags & LLKHF_ALTDOWN.0) != 0 || modifier_is_down(held_vks, 0x12, VK_LMENU.0, VK_RMENU.0);
    let ctrl_down = modifier_is_down(held_vks, 0x11, VK_LCONTROL.0, VK_RCONTROL.0);
    let shift_down = modifier_is_down(held_vks, 0x10, VK_LSHIFT.0, VK_RSHIFT.0);
    let win_down = modifier_is_down(held_vks, 0x5b, VK_LWIN.0, VK_RWIN.0);
    (required & MOD_ALT.0 != 0) == alt_down
        && (required & MOD_CONTROL.0 != 0) == ctrl_down
        && (required & MOD_SHIFT.0 != 0) == shift_down
        && (required & MOD_WIN.0 != 0) == win_down
}

impl LowLevelHotkeyState {
    pub(super) fn reset_after_reinstall(&mut self, preserve_swallowed_fallbacks: bool) {
        if preserve_swallowed_fallbacks {
            self.held_vks
                .retain(|vk| self.swallowed_fallback_vks.contains(vk));
        } else {
            self.held_vks.clear();
            self.swallowed_fallback_vks.clear();
        }
        self.win_tap.clear_active();
    }

    pub(super) fn recent(&self, id: i32, now: Instant) -> bool {
        self.dedup.recent(id, now)
    }

    pub(super) fn record(&self, id: i32, now: Instant) {
        self.dedup.record(id, now);
    }

    fn match_fallback_ids(&mut self, vk: u32, flags: u32, now: Instant) -> (bool, Vec<i32>) {
        if !self.held_vks.insert(vk) {
            return (false, Vec::new());
        }

        let mut ids = Vec::new();
        for (&id, &(mods, bound_vk)) in &self.bindings {
            if bound_vk != vk || !fallback_modifiers_match(mods, flags, &self.held_vks) {
                continue;
            }
            if self.recent(id, now) {
                continue;
            }
            self.record(id, now);
            ids.push(id);
        }
        (true, ids)
    }

    pub(super) fn match_fallback_hotkeys(
        &mut self,
        vk: u32,
        flags: u32,
        now: Instant,
    ) -> HookAction {
        let (_, ids) = self.match_fallback_ids(vk, flags, now);
        if ids.is_empty() {
            HookAction::Pass
        } else {
            HookAction::PostFallbacks {
                hwnd: self.hwnd,
                ids,
                swallow_key: false,
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn process_key_event(
        &mut self,
        vk: u32,
        scan: u32,
        flags: u32,
        extra: usize,
        is_down: bool,
        now: Instant,
        is_physically_down: impl Fn(u32) -> bool,
    ) -> HookAction {
        let injected = (flags & LLKHF_INJECTED.0) != 0;
        if injected && extra == WINCAST_INJECTED_TAG {
            return HookAction::Pass;
        }
        if !is_trackable_vk(vk) {
            return HookAction::Pass;
        }
        if !is_down {
            self.held_vks.remove(&vk);
            if !is_win_vk(vk) && self.swallowed_fallback_vks.remove(&vk) {
                return HookAction::Swallow;
            }
            return match self.win_tap.release(vk, injected) {
                WinReleaseOutcome::Pass => HookAction::Pass,
                WinReleaseOutcome::Swallow => HookAction::Swallow,
                WinReleaseOutcome::BareToggle => HookAction::BareWinTap {
                    hwnd: self.hwnd,
                    should_deliver: !self.dedup.recent_within(
                        WIN_TAP_HOTKEY_ID,
                        now,
                        WIN_TAP_BOUNCE_WINDOW,
                    ),
                },
            };
        }

        if !is_win_vk(vk) && self.swallowed_fallback_vks.contains(&vk) {
            return HookAction::Swallow;
        }

        if !injected && is_win_vk(vk) {
            let within_grace = self
                .win_tap
                .last_win_down
                .is_some_and(|at| now.saturating_duration_since(at) < WIN_STALE_PRUNE_GRACE);
            self.held_vks.retain(|&key| {
                let key_win = win_bit(key);
                // Swallowed pending Win keys and swallowed fallback trigger keys never reached
                // win32k, so GetAsyncKeyState reports 0; never prune them here. Keep just-forwarded
                // Win keys during the brief grace window.
                if (key_win != 0
                    && ((self.win_tap.pending_mask & key_win) != 0
                        || (within_grace && (self.win_tap.forwarded_mask & key_win) != 0)))
                    || self.swallowed_fallback_vks.contains(&key)
                {
                    return true;
                }
                is_physically_down(key)
            });
            let outcome = self.win_tap.press(vk, &self.held_vks, now);
            self.held_vks.insert(vk);
            return match outcome {
                WinPressOutcome::Swallow => HookAction::Swallow,
                WinPressOutcome::Pass => HookAction::Pass,
            };
        }

        if self.win_tap.pending_mask != 0 {
            if injected && (vk == FOREIGN_START_MASK_VK || is_win_vk(vk)) {
                self.win_tap.suppress_toggle = true;
                return HookAction::Pass;
            }
            // Let secondary modifiers (Alt/Shift/Ctrl) pass straight through to win32k while
            // keeping Win pending: prevents fast 3-key chords like Win+Alt+W or Win+Shift+S from
            // reordering the trigger key ahead of a SendInput modifier replay, and ensures aborted
            // Win+Shift / Win+Alt gestures never expose Win DOWN to win32k at all.
            if is_modifier_vk(vk) {
                self.held_vks.insert(vk);
                self.win_tap.suppress_toggle = true;
                return HookAction::Pass;
            }
            let (inserted, ids) = self.match_fallback_ids(vk, flags, now);
            if !ids.is_empty() {
                self.win_tap.suppress_toggle = true;
                self.swallowed_fallback_vks.insert(vk);
                return HookAction::PostFallbacks {
                    hwnd: self.hwnd,
                    ids,
                    swallow_key: true,
                };
            }
            if inserted && let Some(win_vk) = self.win_tap.promote_pending_to_forwarded() {
                return HookAction::ReplayWinChord {
                    win_vk,
                    key_vk: vk,
                    key_scan: scan as u16,
                    key_extended: (flags & LLKHF_EXTENDED.0) != 0,
                };
            }
            self.win_tap.suppress_toggle = true;
            return HookAction::Pass;
        }

        self.match_fallback_hotkeys(vk, flags, now)
    }
}

pub(super) fn event_for_native_hotkey(id: i32) -> PlatformEvent {
    if id == DEFAULT_TOGGLE_HOTKEY_ID {
        PlatformEvent::ToggleLauncher
    } else {
        PlatformEvent::HotkeyTriggered { id }
    }
}

pub(super) fn event_for_fallback_hotkey(id: i32) -> PlatformEvent {
    if id == DEFAULT_TOGGLE_HOTKEY_ID || id == WIN_TAP_HOTKEY_ID {
        PlatformEvent::ToggleLauncher
    } else {
        PlatformEvent::HotkeyTriggered { id }
    }
}

unsafe extern "system" fn low_level_hotkey_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        LAST_HOOK_EVENT_TICK_MS.store(unsafe { GetTickCount64() }, Ordering::Relaxed);
        // SAFETY: WH_KEYBOARD_LL supplies a KBDLLHOOKSTRUCT for non-negative hook codes.
        let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let msg = wparam.0 as u32;
        let is_down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
        let is_up = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
        if (kb.flags.0 & LLKHF_INJECTED.0) != 0 && kb.dwExtraInfo == WINCAST_INJECTED_TAG {
            return unsafe { CallNextHookEx(None, code, wparam, lparam) };
        }
        if is_down || is_up {
            let now = Instant::now();
            let (action, target_pid) = LOW_LEVEL_HOTKEY_STATE.with(|slot| {
                let Ok(mut guard) = slot.try_borrow_mut() else {
                    return (HookAction::Pass, 0);
                };
                let Some(state) = guard.as_mut() else {
                    return (HookAction::Pass, 0);
                };
                let act = state.process_key_event(
                    kb.vkCode,
                    kb.scanCode,
                    kb.flags.0,
                    kb.dwExtraInfo,
                    is_down,
                    now,
                    is_key_physically_down,
                );
                (act, state.target_pid)
            });

            match action {
                HookAction::Pass => {}
                HookAction::Swallow => return LRESULT(1),
                HookAction::BareWinTap {
                    hwnd,
                    should_deliver,
                } => {
                    if should_deliver {
                        LOW_LEVEL_HOTKEY_STATE.with(|slot| {
                            if let Ok(mut guard) = slot.try_borrow_mut()
                                && let Some(state) = guard.as_mut()
                            {
                                state.record(WIN_TAP_HOTKEY_ID, now);
                            }
                        });
                        if target_pid != 0 {
                            let _ = unsafe { AllowSetForegroundWindow(target_pid) };
                        }
                        // SAFETY: The target message window outlives this hook.
                        let _ = unsafe {
                            PostMessageW(
                                Some(hwnd),
                                WM_APP_HOTKEY_FALLBACK,
                                WPARAM(WIN_TAP_HOTKEY_ID as usize),
                                LPARAM(0),
                            )
                        };
                    }
                    return LRESULT(1);
                }
                HookAction::ReplayWinChord {
                    win_vk,
                    key_vk,
                    key_scan,
                    key_extended,
                } => {
                    let sent = send_win_chord_replay(win_vk, key_vk, key_scan, key_extended);
                    if sent == 2 {
                        return LRESULT(1);
                    }
                    if sent == 0 {
                        LOW_LEVEL_HOTKEY_STATE.with(|slot| {
                            if let Ok(mut guard) = slot.try_borrow_mut()
                                && let Some(state) = guard.as_mut()
                            {
                                state.win_tap.revert_failed_replay(win_vk);
                            }
                        });
                    }
                }
                HookAction::PostFallbacks {
                    hwnd,
                    ids,
                    swallow_key,
                } => {
                    if target_pid != 0 {
                        let _ = unsafe { AllowSetForegroundWindow(target_pid) };
                    }
                    for id in ids {
                        // SAFETY: The target message window outlives this hook.
                        let _ = unsafe {
                            PostMessageW(
                                Some(hwnd),
                                WM_APP_HOTKEY_FALLBACK,
                                WPARAM(id as usize),
                                LPARAM(0),
                            )
                        };
                    }
                    if swallow_key {
                        return LRESULT(1);
                    }
                }
            }
        }
    }
    // SAFETY: Preserve the system-wide keyboard hook chain.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
