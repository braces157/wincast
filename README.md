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

Wincast brings **Raycast-grade keyboard speed and Windows 11 Fluent glass craft** to Windows in a single self-contained native Rust executable — zero Electron overhead, zero background browser engine, 0% idle CPU, and crisp Win32 DWM Mica / Acrylic glass in both Dark and Light themes.

- **Instant zero-flash open:** Uses Win32 `DWMWA_CLOAK` + `DwmFlush()` to keep the window hidden until the software renderer finishes presenting frame 0 — snapping straight onto screen with zero gray backdrop flash or sluggish opacity fade.
- **Full Mode & Simple Mode:** Choose between the full fixed-frame canvas (`Compact 780×490`, `Default 920×580`, `Large 1040×640`) with the `Alt+1–5` Favorites Dock and Live Root Inspector, or toggle **Simple Mode** in *Settings → Appearance* to open as a floating `56px` Spotlight-style search bar that expands smoothly downward into a clean single-column list (`640×440`, `720×480`, `820×540`) as you type.
- **Visual Appearance & HiDPI 1:1 Craft:** Pick **Mica**, **Acrylic**, or **Solid** materials, **6 WCAG-verified Accent Presets** (Fluent Sky, Indigo, Orchid, Coral, Emerald, Monochrome), Dark / Light / System themes, Comfortable or Compact density, and crisp 1:1 HiDPI native app icons (256px Lanczos-3 resampling) with async clipboard image thumbnails.
- **Native File Search & Optional Instant NTFS Service:** Zero-admin parallel walker + live `ReadDirectoryChangesW` watcher out of the box, with an optional elevated `WincastNtfsIndex` Windows service that reads NTFS MFT/USN journals for instant whole-disk search over millions of files.
- **Favorites, System-Wide Global Hotkeys & Custom Aliases:** Pin any app or command (`Ctrl+D`), bind a global Windows hotkey to any app, command, or window snap layout (`Ctrl+H`), and assign short instant-launch aliases (`f`, `ai`, `v`).
- **Fully Customizable Keybinds & 8-Tab Live Settings (`Ctrl+,`):** Rebind any in-app shortcut (including single keys like `Tab`, `F1`–`F12`, `Shift+Enter`, or any `Ctrl`/`Alt` chord) with a click-to-record picker — all persisted in SQLite and applied live without restarting.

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
      <br><sub><strong>Root Search (Light)</strong> — Favorites Dock, crafted category tiles &amp; Live Root Inspector</sub>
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
| **Root Search & Live Inspector** | `Alt+1–5` Favorites Quick-Launch Dock, data-backed Live Preview Pane (app stats, file metadata, FX breakdowns, quick actions), `Favorites` → `Suggestions` → `Commands` → `Applications` ranking |
| **Applications & Open Windows** | Start Menu + Microsoft Store (UWP) discovery with 1:1 HiDPI 256px Lanczos-3 icons, frecency ranking, **Run as Administrator** (`Ctrl+Shift+Enter`), **Reveal in Explorer** (`Ctrl+E`), window focus/close/quit |
| **Search Files (`f `)** | Inline Root Search file hits + dedicated split-pane view with `All` / `Folders` / `Documents` / `Images` / `Code` / `Archives` filters (`Ctrl+F`), folder drill-in (`Tab`), lazy code & image preview, `Everything`-style operators (`ext:rs !target`) |
| **Favorites, Hotkeys & Aliases** | Pin items to the top (`Ctrl+D`), bind global Windows hotkeys to any app/command/window layout (`Ctrl+H`), set short custom aliases (`f` → Search Files, `v` → VS Code) |
| **Window Management (`wm `)** | DWM shadow-compensated snapping: Halves, Thirds, Two-Thirds, Center 70%, Maximize, Next/Previous Monitor — all bindable to global hotkeys |
| **Clipboard History (`cb `)** | Local SQLite + async PNG thumbnail history with `All / Text / Images / Colors / Links / Files` filter pills, live color swatches, pinning, deduplication, direct paste (`SendInput`), and automatic UIPI elevation fallback |
| **Quicklinks & Snippets** | Built-in Library manager in Settings (`{query}` URL templates + `{date}`, `{time}`, `{clipboard}` snippet tokens) |
| **Calculator & Utilities** | Instant math, unit & live/offline multi-currency conversions (`fend-core`) with big-metric Inspector hero, direct URL/path opener, HEX/RGB/HSL color converter, UUID v4 & strong password generator, Unix epoch converter |
| **Full-Canvas Ask AI (`ai ` / `Tab`)** | Streaming AI chat rendered across the full body canvas with structured monospace code blocks, **Ollama**, **OpenAI**, **Anthropic**, **Gemini**, **DeepSeek**, and OpenAI-compatible endpoints, plus Windows Credential Manager API key storage |
| **System & Media Commands** | Play/Pause, Next/Prev Track, Mute Volume, Lock Screen, Sleep, Toggle Windows Dark/Light Mode, Empty Recycle Bin, Task Manager, Copy Local IP, Restart Explorer, Custom Scripts folder |

---

## Default Keyboard Shortcuts

All launcher & action shortcuts can be customized in **Settings → Shortcuts** and **Settings → Hotkeys & Favs**.

| Action | Default Shortcut |
| :--- | :--- |
| Toggle Wincast (Global) | `Alt+Space` *(record any custom chord in Settings → General)* |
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
| Launch Dock Favorite / Result | `Alt+1` … `Alt+5` *(empty Dock)* · `Alt+1` … `Alt+9` *(typed query)* |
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
- **Rust toolchain** (`rustup`, Edition 2024 / Rust 1.85+) with MSVC build tools (`x86_64-pc-windows-msvc`)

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
- `WINCAST_DATA_DIR=<path>`: run an isolated profile with its own SQLite database, index, and single-instance mutex.

### Optional: Instant Whole-Disk NTFS Index Service
Wincast works immediately without admin privileges using its parallel local indexer and live directory watcher. For instant whole-disk search over millions of files via NTFS MFT + USN Journals, toggle **Enable NTFS Service** inside **Settings → Search & Files** (one-time UAC prompt installs `WincastNtfsIndex`).

---

## Architecture

```text
wincast/
├── src/
│   ├── main.rs            # Entry point, single-instance guard, winit/Slint lifecycle & DWM uncloak
│   ├── app_state.rs       # UI state machine, Simple Mode geometry sync, keybind router, icon pipeline
│   ├── inspector.rs       # Data-backed Root Inspector, Favorites Dock builder, Markdown block parser
│   ├── ui_bridge.rs       # Inspector/Dock bindings, color swatches, streaming AI canvas bridge
│   ├── settings_ui.rs     # Live Settings sync, global hotkey registration, Library CRUD
│   ├── core/              # SearchEngine, frecency/Favorites/Aliases ranking, AppSettings, SQLite WAL
│   ├── indexer/           # Parallel walker, ReadDirectoryChangesW, NTFS MFT/USN Windows service
│   ├── platform/          # Win32 Mica/Acrylic + DWMWA_CLOAK host, HiDPI icon loader, tray & hotkeys
│   ├── providers/         # Apps, Files, Clipboard, Calculator, Utilities, Window Mgmt, Quicklinks, System
│   └── extensions/        # Streaming AI Chat + Script Commands
├── ui/
│   ├── app.slint          # Root launcher window (Full & Simple Modes) & keyboard capture router
│   ├── theme.slint        # WCAG 2.1 AA Dark & Light glass tokens + 6 Accent Presets
│   └── components/        # SearchBar, FavoritesDock, ResultList, PreviewPane, AiPanel, ActionPanel, FooterBar, Settings tabs
├── assets/                # Brand identity marks, crafted gradient category SVGs, Windows .ico resources
└── website/               # Interactive Wincast landing page & live launcher showcase
```

Visual tokens and automated WCAG 2.1 AA / brand-SVG invariants are defined and enforced directly in [ui/theme.slint](ui/theme.slint) and [tests/design_invariants.rs](tests/design_invariants.rs).

---

## License

Released under the [MIT License](LICENSE).
