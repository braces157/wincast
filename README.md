<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/masters/png/wincast-horizontal-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/masters/png/wincast-horizontal-color.png">
    <img alt="Wincast" src="assets/brand/masters/png/wincast-horizontal-dark.png" height="72">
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

Wincast brings **Raycast-grade keyboard speed and visual restraint** to Windows in a single self-contained native Rust executable — zero Electron overhead, zero background browser engine, 0% idle CPU, and crisp Win32 DWM Acrylic / Mica glass in both Dark and Light themes.

- **Fixed-frame geometry (zero layout jumps):** Constant user-chosen window dimensions (`Compact 680×430`, `Default 750×475`, `Large 840×540`) across Root Search, Search Files, Clipboard History, AI Chat, and Settings — dead-centered on your focused, cursor, or primary monitor.
- **Raycast-style Root Search:** Clean `Favorites` → `Suggestions` → `Commands` → `Applications` home layout, plus inline `Files` hits and instant `Calculator` / `Utilities` results as you type.
- **Native File Search & Optional Instant NTFS Service:** Zero-admin parallel walker + live `ReadDirectoryChangesW` watcher out of the box, with an optional elevated `WincastNtfsIndex` Windows service that reads NTFS MFT/USN journals for instant whole-disk search over millions of files.
- **Favorites, System-Wide Global Hotkeys & Custom Aliases:** Pin any app or command (`Ctrl+D`), bind a global Windows hotkey to any app, command, or window snap layout (`Ctrl+H`), and assign short instant-launch aliases (`c`, `v`, `t`).
- **Fully Customizable Keybinds & 8-Tab Live Settings (`Ctrl+,`):** Rebind any in-app shortcut (including single keys like `Tab`, `F1`–`F12`, `Shift+Enter`, or any `Ctrl`/`Alt` chord) with a click-to-record picker — all persisted in SQLite and applied live without restarting.

---

## Screenshots

<table>
  <tr>
    <td width="50%" align="center">
      <img src="docs/screenshots/search-files-dark.png" alt="Search Files split view (Dark)">
      <br><sub><strong>Search Files (Dark)</strong> — split inspector with code snippet preview &amp; metadata</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/screenshots/action-panel-dark.png" alt="Action Panel overlay (Dark)">
      <br><sub><strong>Action Panel</strong> — filterable contextual actions with live custom keybinds</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/screenshots/settings-hotkeys-dark.png" alt="Settings — Hotkeys, Favorites & Aliases">
      <br><sub><strong>Settings → Hotkeys &amp; Favs</strong> — pinned favorites, system-wide hotkeys &amp; aliases</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/screenshots/settings-shortcuts-dark.png" alt="Settings — Keyboard Shortcuts">
      <br><sub><strong>Settings → Shortcuts</strong> — live click-to-record keybind customization</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/screenshots/settings-appearance-light.png" alt="Settings — Appearance (Light Mode)">
      <br><sub><strong>Light Mode</strong> — WCAG-verified Frosted / Balanced / Solid glass themes</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/screenshots/search-files-light.png" alt="Search Files (Light Mode)">
      <br><sub><strong>Search Files (Light)</strong> — type filters, folder drill-in &amp; live preview</sub>
    </td>
  </tr>
</table>

---

## Features

| Area | Capabilities |
| :--- | :--- |
| **Applications & Open Windows** | Start Menu + Microsoft Store (UWP) discovery, frecency ranking, **Run as Administrator** (`Ctrl+Shift+Enter`), **Reveal in Explorer** (`Ctrl+E`), window focus/close/quit |
| **Search Files (`f `)** | Inline Root Search file hits + dedicated split-pane view with `All` / `Folders` / `Documents` / `Images` / `Code` / `Archives` filters (`Ctrl+F`), folder drill-in (`Tab`), lazy code & image preview, `Everything`-style operators (`ext:rs !target`) |
| **Favorites, Hotkeys & Aliases** | Pin items to the top (`Ctrl+D`), bind global Windows hotkeys to any app/command/window layout (`Ctrl+H`), set short custom aliases (`v` → VS Code) |
| **Window Management (`wm `)** | DWM shadow-compensated snapping: Halves, Thirds, Two-Thirds, Center 70%, Maximize, Next/Previous Monitor — all bindable to global hotkeys |
| **Clipboard History (`cb `)** | Local SQLite + PNG image history with pinning, deduplication, direct paste (`SendInput`), and automatic UIPI elevation fallback |
| **Quicklinks & Snippets** | Built-in Library manager in Settings (`{query}` URL templates + `{date}`, `{time}`, `{clipboard}` snippet tokens) |
| **Calculator & Utilities** | Instant math, unit & live/offline currency conversions (`fend-core`), direct URL/path opener, HEX/RGB/HSL color converter, UUID v4 & strong password generator, Unix epoch converter |
| **Quick AI (`ai ` / `Tab`)** | Streaming AI chat supporting **Ollama**, **OpenAI**, **Anthropic**, **Gemini**, **DeepSeek**, and OpenAI-compatible endpoints with Windows Credential Manager API key storage |
| **System & Media Commands** | Play/Pause, Next/Prev Track, Mute Volume, Lock Screen, Sleep, Toggle Windows Dark/Light Mode, Empty Recycle Bin, Task Manager, Copy Local IP, Restart Explorer, Custom Scripts folder |

---

## Default Keyboard Shortcuts

All launcher & action shortcuts can be customized in **Settings → Shortcuts** and **Settings → Hotkeys & Favs**.

| Action | Default Shortcut |
| :--- | :--- |
| Toggle Wincast (Global) | `Alt+Space` *(record any custom chord in Settings → General)* |
| Open / Close Settings | `Ctrl+,` |
| Open Action Panel | `Ctrl+K` *(supports single-key bindings like `Tab`)* |
| Run App as Administrator | `Ctrl+Shift+Enter` |
| Reveal App / File in Explorer | `Ctrl+E` |
| Copy Path | `Ctrl+Shift+C` |
| Pin / Unpin Favorite | `Ctrl+D` |
| Assign Global Hotkey to Item | `Ctrl+H` |
| Open in Terminal | `Ctrl+T` |
| Cycle File Type Filter | `Ctrl+F` |
| Quick Launch Top 1–9 | `Alt+1` … `Alt+9` |
| Navigate / Back / Dismiss | `↑` / `↓` (`Ctrl+P` / `Ctrl+N`), `Tab`, `Esc` |

---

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
│   ├── main.rs            # Entry point, single-instance guard, winit/Slint lifecycle
│   ├── app_state.rs       # UI state machine, dynamic keybind router, async icon/preview pipeline
│   ├── settings_ui.rs     # Live Settings sync, global hotkey registration, Library CRUD
│   ├── core/              # SearchEngine, frecency/Favorites/Aliases ranking, AppSettings, SQLite WAL
│   ├── indexer/           # Parallel walker, ReadDirectoryChangesW, NTFS MFT/USN Windows service
│   ├── platform/          # Win32 Acrylic/Mica host, tray & hotkey loop, Startup registry, Credential Manager
│   ├── providers/         # Apps, Files, Clipboard, Calculator, Utilities, Window Mgmt, Quicklinks, System
│   └── extensions/        # Streaming AI Chat + Script Commands
├── ui/
│   ├── app.slint          # Fixed-size root window & keyboard capture router
│   ├── theme.slint        # WCAG-verified Dark & Light glass tokens
│   └── components/        # SearchBar, ResultList, PreviewPane, ActionPanel, FooterBar, Settings tabs
└── assets/                # Brand identity marks, Windows .ico resources, monochrome SVG icons
```

See [DESIGN.md](DESIGN.md) for the full visual system, spacing scale, and verified WCAG 2.1 contrast tables.

---

## License

Released under the [MIT License](LICENSE).
