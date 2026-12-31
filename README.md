<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/masters/wincast-horizontal-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/masters/wincast-horizontal-color.svg">
    <img alt="Wincast" src="assets/brand/masters/wincast-horizontal-dark.svg" width="360">
  </picture>

  <p><strong>A fast, native Windows 11 command palette &amp; launcher inspired by Raycast — built with Rust, Slint, and Win32 Acrylic.</strong></p>

  <p>
    <a href="https://github.com/braces157/wincast/actions/workflows/ci.yml"><img src="https://github.com/braces157/wincast/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
    <img src="https://img.shields.io/badge/Windows-11%20%2F%2010-0078D4?logo=windows&logoColor=white" alt="Windows 11 / 10">
    <img src="https://img.shields.io/badge/Rust-2024%20Edition-DEA584?logo=rust&logoColor=black" alt="Rust 2024">
    <img src="https://img.shields.io/badge/UI-Slint%201.19-2379F4" alt="Slint 1.19">
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-green.svg" alt="MIT License"></a>
  </p>

  <br>

  <img src="docs/screenshots/root-search-dark.png" alt="Wincast Root Search in Dark Mode" width="760">
</div>

---

## Why Wincast?

Wincast brings **Raycast-grade keyboard speed and Windows 11 Fluent glass craft** to Windows in a single self-contained native Rust executable — zero Electron overhead, zero background browser engine, and native Win32 DWM Mica / Acrylic glass in both Dark and Light themes.

- **Instant zero-flash open & reliable `Win` key hook:** Keeps the launcher hidden via DWM cloaking until frame 0 is presented, and runs its low-level keyboard hook on a dedicated high-priority thread with automatic Explorer/sleep recovery so bare `Win` taps open Wincast cleanly without breaking `Win+*` shortcuts or external window managers.
- **Optional Run as Administrator Mode:** Enable **Run as Administrator** in *Settings → General* to keep bare `Win` and global hotkeys working over elevated windows (Task Manager, Admin terminals, installers) with a UAC-free elevated startup task, while still launching normal apps de-escalated through Explorer.
- **Full Mode & Simple Mode:** Switch between the full fixed-frame canvas (with the expanded `Alt+1–9` Favorites Dock and Live Root Inspector) and **Simple Mode** in *Settings → Appearance*, which opens as a compact Spotlight-style search bar that expands downward as you type.
- **Visual Appearance & HiDPI Craft:** Pick **Mica**, **Acrylic**, or **Solid** materials, **6 WCAG-verified Accent Presets** (Fluent Sky, Indigo, Orchid, Coral, Emerald, Monochrome), Dark / Light / System themes, Comfortable or Compact density, and HiDPI native app icons with async clipboard thumbnails.
- **Native File Search & Optional Instant NTFS Service:** The built-in folder scanner and directory watcher work without admin rights. For whole-disk search, the optional elevated `WincastNtfsIndex` service reads the NTFS file table and change journal and saves the index on disk.
- **Favorites, System-Wide Global Hotkeys & Custom Aliases:** Pin any app or command (`Ctrl+D`), bind a global Windows hotkey to any app, command, or window snap layout (`Ctrl+H`), and assign short instant-launch aliases (`f`, `ai`, `v`).
- **96 Built-in Plugins You Can Switch Off:** Emoji, timers, to-dos, QR codes, text from images, a screen color picker, world clock, Wi-Fi passwords, JSON, Base64, hashes, cron and many more. Try `emoji fire` or `timer 10m tea`. See the [plugin list](docs/PLUGINS.md).
- **Fully Customizable Keybinds & 9-Tab Live Settings (`Ctrl+,`):** Rebind any in-app shortcut (including single keys like `Tab`, `F1`–`F12`, `Shift+Enter`, or any `Ctrl`/`Alt` chord) with a click-to-record picker — all persisted in SQLite and applied live without restarting.

---

## Screenshots

<table>
  <tr>
    <td width="50%" align="center">
      <img src="docs/screenshots/simple-mode-collapsed-dark.png" alt="Simple Mode floating search bar">
      <br><br>
      <img src="docs/screenshots/simple-mode-expanded-dark.png" alt="Simple Mode expanded single-column results">
      <br><sub><strong>Simple Mode</strong> — floating 56px search bar expanding downward into a clean single-column list</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/screenshots/simple-mode-settings-dark.png" alt="Settings — Appearance (Dark Mode)">
      <br><sub><strong>Settings → Appearance</strong> — Mica / Acrylic / Solid cards, Simple Mode toggle &amp; 6 Accent Presets</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/screenshots/search-files-dark.png" alt="Search Files split view (Dark)">
      <br><sub><strong>Search Files</strong> — split inspector with live code preview, filters &amp; folder drill-in</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/screenshots/clipboard-dark.png" alt="Clipboard History (Dark)">
      <br><sub><strong>Clipboard History</strong> — All / Text / Images / Colors / Links / Files filters &amp; live color swatch hero</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/screenshots/ai-panel-dark.png" alt="Full-Canvas AI Answer (Dark)">
      <br><sub><strong>Full-Canvas Ask AI</strong> — streaming Markdown with structured code blocks &amp; one-click paste</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/screenshots/action-panel-dark.png" alt="Action Panel overlay (Dark)">
      <br><sub><strong>Action Panel</strong> — target-aware popover with filterable contextual actions &amp; custom keybinds</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/screenshots/root-search-light.png" alt="Root Search (Light Mode)">
      <br><sub><strong>Root Search (Light)</strong> — Favorites Dock, outlined icons &amp; Live Root Inspector</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/screenshots/settings-appearance-light.png" alt="Settings — Appearance (Light Mode)">
      <br><sub><strong>Appearance (Light)</strong> — WCAG 2.1 AA porcelain glass across Mica, Acrylic &amp; Solid</sub>
    </td>
  </tr>
</table>

---

## Features

| Area | Capabilities |
| :--- | :--- |
| **Simple Mode & Appearance** | Spotlight-style floating search bar that expands downward on typing (hiding Dock, Preview & Ask AI non-destructively), Mica / Acrylic / Solid glass cards, 6 Accent Presets, Dark / Light / System themes, Compact / Comfortable row density, zero-flash instant open |
| **Root Search & Live Inspector** | Scrollable `Alt+1–9` Favorites Quick-Launch Dock (apps, commands, window layouts, quicklinks, snippets) with empty-root deduplication, data-backed Live Preview Pane (app stats, file metadata, FX breakdowns, quick actions), `Favorites` → `Suggestions` → `Commands` → `Applications` ranking |
| **Applications & Open Windows** | Start Menu + Microsoft Store (UWP) discovery with 1:1 HiDPI 256px Lanczos-3 icons, frecency ranking, **Run as Administrator** (`Ctrl+Shift+Enter`), **Reveal in Explorer** (`Ctrl+E`), window focus/close/quit |
| **Search Files (`f `)** | Inline Root Search file hits + dedicated split-pane view with `All` / `Folders` / `Documents` / `Images` / `Code` / `Archives` filters (`Ctrl+F`), folder drill-in (`Tab`), lazy code & image preview, `Everything`-style operators (`ext:rs !target`) |
| **Favorites, Hotkeys & Aliases** | Pin items to the top (`Ctrl+D`), bind global Windows hotkeys to any app/command/window layout (`Ctrl+H`), set short custom aliases (`f` → Search Files, `v` → VS Code) |
| **Window Management & Virtual Desktops (`wm `)** | DWM shadow-compensated snapping (Halves, Thirds, Two-Thirds, Center, Maximize, Next/Previous Monitor) plus Windows 11 virtual desktop switching and window moves — all bindable to global hotkeys |
| **Kill Process (`kill `)** | Live process tree search grouped by application or exact PID, with process-identity verification and descendant termination |
| **Clipboard History (`cb `)** | Local SQLite + async PNG thumbnail history with `All / Text / Images / Colors / Links / Files` filter pills, live color swatches, pinning, deduplication, direct paste (`SendInput`), and automatic UIPI elevation fallback |
| **Smart Paste (`sp `)** | Instant offline text cleanup (plain text, single-line join, tracking-URL strip) plus optional translation and AI rewrite; passive clipboard browsing never sends network requests until you explicitly invoke a cloud transform |
| **Quicklinks & Snippets** | Built-in Library manager in Settings (`{query}` URL templates + `{date}`, `{time}`, `{clipboard}` snippet tokens) |
| **Calculator & Utilities** | Instant math, unit & live/offline multi-currency conversions (`fend-core`) with big-metric Inspector hero, direct URL/path opener, HEX/RGB/HSL color converter, UUID v4 & strong password generator, Unix epoch converter |
| **Full-Canvas Ask AI (`ai ` / `Tab`)** | Streaming AI chat rendered across the full body canvas with structured monospace code blocks, **Ollama**, **OpenAI**, **Anthropic**, **Gemini**, **DeepSeek**, and OpenAI-compatible endpoints, plus Windows Credential Manager API key storage |
| **Plugins** | 96 small tools for everyday use, text, development, the system and the web, each with its own switch in *Settings → Plugins* and a master switch for all. They load nothing in advance, and use the internet only after `Enter`. Pin a plugin with `Ctrl+D`, or give it a hotkey with `Ctrl+H` ([full list](docs/PLUGINS.md)) |
| **System & Media Commands** | Play/Pause, Next/Prev Track, Mute Volume, Lock Screen, Sleep, Toggle Windows Dark/Light Mode, Empty Recycle Bin, Task Manager, Copy Local IP, Restart Explorer, Custom Scripts folder |

---

## Default Keyboard Shortcuts

All launcher & action shortcuts can be customized in **Settings → Shortcuts** and **Settings → Hotkeys & Favs**.

| Action | Default Shortcut |
| :--- | :--- |
| Toggle Wincast (Global) | `Win` *(bare tap)* or `Alt+Space` *(record any custom chord in Settings → General)* |
| Open / Close Settings | `Ctrl+,` |
| Open Action Panel | `Ctrl+K` *(supports single-key bindings like `Tab`)* |
| Ask AI / Stream Current Query | `Tab` *(drills into folders when in Search Files)* |
| Run App as Administrator | `Ctrl+Shift+Enter` |
| Reveal App / File in Explorer | `Ctrl+E` |
| Copy Path | `Ctrl+Shift+C` |
| Pin / Unpin Favorite | `Ctrl+D` |
| Assign Global Hotkey to Item | `Ctrl+H` |
| Open in Terminal | `Ctrl+T` |
| Cycle File Type Filter | `Ctrl+F` |
| Launch Dock Favorite / Result | `Alt+1` … `Alt+9` *(pinned Dock favorites when empty, or ranked results when typing)* |
| Navigate / Jump / Back / Dismiss | `↑` / `↓` (`Ctrl+P` / `Ctrl+N`), `PageUp` / `PageDown`, `Backspace`, `Esc` |

---

## External hotkey integrations

Hotkey tools and window managers can toggle a running Wincast instance in three ways (all avoiding simulated keystrokes):

1. **Targeted message (recommended):** post `Wincast_Toggle` to Wincast's `HWND_MESSAGE` window (`WincastMessageWindow`).
2. **Broadcast message:** send `Wincast_Toggle` via `HWND_BROADCAST` (received by Wincast's hidden top-level `WincastBroadcastWindow`, with UIPI message filtering allowed for cross-elevation tools).
3. **CLI flag:** run `wincast.exe --toggle` (or `--show`), which grants foreground permission to the running instance and exits immediately.

Use `Wincast_Show` to open or refocus the launcher without closing it.

```cpp
#include <windows.h>

bool ToggleWincast() {
    const UINT message = RegisterWindowMessageW(L"Wincast_Toggle");
    const HWND window = FindWindowExW(HWND_MESSAGE, nullptr, L"WincastMessageWindow", L"Wincast");
    return message != 0 && window != nullptr && PostMessageW(window, message, 0, 0);
}
```

Post once per tap. A successful return means Windows queued the message. If Wincast is unavailable, skip the tap to avoid a shortcut collision. If multiple profiles are running, use `GetWindowThreadProcessId` to select the intended window.

## Building from Source

### Prerequisites
- **Windows 10 / 11** (64-bit)
- **Rust toolchain** (`rustup`, Edition 2024 / Rust 1.95+ for locked Slint 1.19) with MSVC build tools (`x86_64-pc-windows-msvc`)

### Build & Run
```powershell
git clone https://github.com/braces157/wincast.git
cd wincast

# Run the test suite
cargo test

# Build an optimized standalone release executable
cargo build --release

# Launch Wincast
.\target\release\wincast.exe
```

Launch flags:
- `--background` / `--minimized`: start quietly in the system tray (used by the **Launch at Windows Startup** toggle in Settings).
- `--toggle` / `--show`: signal an already-running Wincast instance to toggle or focus, then exit.
- `--replace-existing`: wait briefly for an existing instance to exit before acquiring the single-instance mutex (used when switching between standard and elevated mode).
- `--install-elevated-startup` / `--uninstall-elevated-startup`: register or remove the elevated `WincastElevated` Windows Task Scheduler entry backing **Run as Administrator** in *Settings → General*.
- `WINCAST_DATA_DIR=<path>`: run an isolated profile with its own SQLite database, index, and single-instance mutex.

### Optional: Instant Whole-Disk NTFS Index Service
Wincast works immediately without admin privileges using its parallel local indexer and live directory watcher. For instant whole-disk search over millions of files via NTFS MFT + USN Journals, toggle **Enable NTFS Service** inside **Settings → Search & Files** (one-time UAC prompt installs `WincastNtfsIndex`).

- **Between searches**, the service checks the change journal every 10 seconds. It applies changes when you search or when the backlog reaches 2 MiB.
- **Memory use** rises during scans and searches. Windows can reclaim unused pages of the disk-backed index when the service goes idle.
- **After a restart**, the service resumes from a valid saved index. Older index formats need a one-time rebuild. The service also rescans weekly, when drives change, or when you request a rebuild. You can keep searching the previous index during a rescan.
- **Upgrading Wincast:** Because `WincastNtfsIndex` runs from its installed copy (`%ProgramFiles%\Wincast\wincast-ntfs-service.exe`), replacing only the launcher executable keeps the old service binary running. After an upgrade that changes NTFS indexing or the snapshot format (such as `v0.3.3` / snapshot v4), run `wincast.exe --install-ntfs-service` as Administrator (or toggle **Disable NTFS** → **Enable NTFS** in Settings) to replace the service binary in place and trigger an automatic rescan.
- **Hard links** appear under each name recorded in the NTFS file table.

---

## Architecture

Wincast is organized into these boundaries:

- **`src/` shell & UI bridge (`main`, `app_state`, `settings_ui`, `inspector`, `ui_bridge`)** — winit/Slint lifecycle, launcher state machine, live settings sync, inspector snapshots, and Slint bindings.
- **`src/core/`** — search engine, frecency/favorites/alias ranking, typed settings, and SQLite WAL persistence.
- **`src/indexer/`** — file arena (in memory or used straight from its file), parallel directory walker, live watcher, query engine, and optional NTFS MFT/USN Windows service.
- **`src/platform/`** — Win32 DWM/Mica/Acrylic window host, global hotkeys & message loop, HiDPI icon extraction (in a helper process that ends when idle), clipboard/paste, monitor management, virtual desktops, and Explorer-delegated launching.
- **`src/plugins/`** — the built-in plugins: one static table ([registry.rs](src/plugins/registry.rs)) and one module per topic.
- **`src/providers/` & `src/extensions/`** — modular search/action providers (Apps, Files, Clipboard, Smart Paste, Kill Process, Window Management, Calculator, Utilities, Quicklinks, System Commands) plus streaming AI chat and script commands.
- **`ui/` & `assets/`** — Slint UI components, WCAG 2.1 AA theme tokens, and brand vector assets.

Visual tokens and automated WCAG 2.1 AA / brand-SVG invariants are enforced directly in [ui/theme.slint](ui/theme.slint) and [tests/design_invariants.rs](tests/design_invariants.rs).

---

## License

Released under the [MIT License](LICENSE).

The icons come from [Fluent System Icons](https://github.com/microsoft/fluentui-system-icons) by Microsoft and [Phosphor Icons](https://github.com/phosphor-icons/core), both under the MIT License. See [assets/icons](assets/icons/README.md).
