# Wincast Design System (`DESIGN.md`)

## 1. Visual Direction: *Achromatic Glass & Precision Chrome*
Wincast is a native Windows 11 launcher built with Rust, Slint (`1.19`), and Win32/DWM Transient Acrylic (`DWMSBT_TRANSIENTWINDOW`). Its visual language combines **Windows 11 Fluent acrylic translucency** (neutral zinc glass, crisp `1px` hairline dividers, `14px` rounded window corners) with **Raycast-grade keyboard ergonomics** (fixed-dimension canvas, persistent split inspector views, zero-latency selection, and an in-app Settings view).

### Core Design Principles
- **Zero window-size jumps**: The window maintains a strictly **fixed size** chosen once by the user in Settings (default **`750 × 475` logical px**). Entering File Search, Clipboard History, AI Chat, or Settings subdivides or swaps content *inside* the exact same frame—never mutating `SetWindowPos` width/height on selection or mode change.
- **Achromatic glass with verified legibility**: Neutral Zinc tints with 3 selectable material opacities (`Frosted`, `Balanced`, `Solid`) ensure Windows 11 DWM Acrylic reflects desktop color subtly while every text token clears **WCAG 2.1 AA (`>= 4.5:1`)** across both Dark and Light themes.
- **Software-renderer crispness**: Zero heavy Gaussian blurs or stacked drop shadows inside Slint (DWM owns backdrop blur and outer window shadow). All chrome uses crisp `1px` dividers, `4px`–`14px` radii, and `0%` idle-CPU conditional animations.

---

## 2. Fixed Window Presets & Spatial Grid

| Preset | Dimensions (logical px) | Placement |
| :--- | :--- | :--- |
| **Compact** | `680 × 430` | Dead-centered horizontally and vertically on work area |
| **Default** | `750 × 475` | Dead-centered horizontally and vertically on work area |
| **Large** | `840 × 540` | Dead-centered horizontally and vertically on work area |

### Internal Layout Rules
- **Single-pane modes** (Root Search, Window Management, Quicklinks): `SearchBar (54px)` + full-width `ResultList (100%)` + docked `FooterBar (40px)`. Root Search **never** auto-opens `PreviewPane`.
- **Split-pane modes** (Search Files, Clipboard History, Snippets, AI Chat): `SearchBar (54px)` + persistent `52%` `ResultList` (`min-width: 280px`) + `1px` vertical `Theme.divider` + persistent `48%` `PreviewPane` + docked `FooterBar (40px)`. The vertical divider terminates cleanly on `FooterBar`'s top `1px` hairline.
- **In-app Settings (`Ctrl+,`)**: Mounted inside the exact same fixed window (`46px` header + `168px` left sidebar + scrollable form + `34px` bottom bar). Focus-loss auto-hide is paused while Settings is open so users can Alt-Tab for API keys or approve UAC prompts.

### Spacing & Radius Tokens
- Outer window corner radius: `14px` (matches Win11 `DWMWCP_ROUND`)
- Panel / card radius: `10px`
- Row selection pill radius: `8px` (`height: 38px` standard, `height: 66px` inline calculator card, `height: 26px` section header)
- Pill / button / filter chip radius: `6px`
- Outlined keycap radius: `4px`
- Action panel popover: `296px` wide, `10px` radius, anchored `10px` from right edge and `8px` above `FooterBar`

---

## 3. Color Tokens (`ui/theme.slint`)

### Dark Mode (`dark_mode: true`)
| Token | Value | Role |
| :--- | :--- | :--- |
| `surface_window` | `rgba(20, 20, 22, 0.82 / 0.91 / 0.98)` | Frosted / Balanced / Solid window glass |
| `surface_elevated` | `rgba(24, 24, 27, 0.98)` | Action panel popover |
| `surface_card` | `rgba(255, 255, 255, 0.035)` | Settings grouped cards & code preview frame |
| `divider` | `rgba(255, 255, 255, 0.08)` | Hairline borders & pane separators |
| `text_primary` | `rgba(240, 240, 242, 1.0)` | Primary labels & query text |
| `text_secondary` | `rgba(168, 168, 178, 1.0)` | Secondary labels & keycaps |
| `text_muted` | `rgba(138, 138, 148, 1.0)` | Hints, paths, section titles |
| `row_selected_bg` | `rgba(255, 255, 255, 0.105)` | Active keyboard selection fill |
| `warning_text` / `destructive` | `rgba(253, 216, 112, 1.0)` / `rgba(255, 99, 99, 1.0)` | Amber warning / red destructive actions |

### Light Mode (`dark_mode: false`)
| Token | Value | Role |
| :--- | :--- | :--- |
| `surface_window` | `rgba(248, 248, 250, 0.85 / 0.93 / 0.99)` | Frosted / Balanced / Solid window glass |
| `surface_elevated` | `rgba(255, 255, 255, 0.98)` | Action panel popover |
| `surface_card` | `rgba(9, 9, 11, 0.03)` | Settings grouped cards & code preview frame |
| `divider` | `rgba(9, 9, 11, 0.09)` | Hairline borders & pane separators |
| `text_primary` | `rgba(20, 20, 24, 1.0)` | Primary labels & query text |
| `text_secondary` | `rgba(72, 72, 82, 1.0)` | Secondary labels & keycaps |
| `text_muted` | `rgba(88, 88, 98, 1.0)` | AA-verified muted hints & section headers |
| `row_selected_bg` | `rgba(9, 9, 11, 0.075)` | Active keyboard selection fill |
| `warning_text` / `destructive` | `rgba(110, 63, 0, 1.0)` / `rgba(180, 35, 24, 1.0)` | Amber warning / red destructive actions |

---

## 4. Typography
- **UI Sans**: `"Segoe UI Variable Text"`
- **Monospace** (calculator answers, keycaps, code snippets): `"Cascadia Mono"`
- **Scale**:
  - Search input: `16.5px` Regular (`400`)
  - Calculator answer: `20px` SemiBold (`600`, monospace)
  - Row title: `13.5px` Regular (`400`) / Medium (`500` selected)
  - Row subtitle & preview body: `12px` Regular (`400`)
  - Code preview: `11.5px` monospace
  - Badges, metadata, keycaps, captions: `9.5px`–`11.5px`

---

## 5. File Search & Inspector UX
- **Inline Root Search**: Queries with `>= 2` characters surface top matching files/folders inline under a `Files` section alongside apps and commands, with shortened `~` parent paths and no forced mode switch.
- **Dedicated `Search Files` View**: Uses a compact `28 × 28px` `←` back button (plus optional folder-scope chip when drilling into a folder) and a right-side Filter chip (`All`, `Folders`, `Documents`, `Images`, `Code`, `Archives`, cycled via click or `Ctrl+F`).
- **Empty State**: Displays Recent Files + quick folder shortcuts rather than index-maintenance commands (which live in Settings → Search & Files).
- **Persistent Inspector (`PreviewPane`)**: Top visual/code/text preview (with `Copy` action) + bottom hairline-separated `Information` key/value metadata table (`Name`, `Where`, `Kind`, `Size`, `Modified`, `Created`).

---

## 6. Keyboard Navigation Map (`AppWindow` Root `FocusScope`)

| Shortcut | Behavior |
| :--- | :--- |
| `Ctrl+,` | Toggle in-app Settings from any mode |
| `Esc` | Close Action Panel → Close Settings → Cancel AI stream → Clear sub-mode query → Return to Root → Clear Root query → Dismiss launcher |
| `Backspace` (empty query) | Pop folder scope (if scoped), else return to Root from sub-mode |
| `↑` / `↓` or `Ctrl+P` / `Ctrl+N` | Move selection up/down (wraps, scrolls accurately across section headers) |
| `PageUp` / `PageDown` | Jump selection by 5 rows |
| `Enter` | Execute primary action (or highlighted action in Action Panel) |
| `Tab` | Empty Root: open Quick AI · Folder in Files: drill into folder · Contextual autocomplete |
| `Ctrl+K` | Toggle Action Panel popover (refocuses search without wiping query on close) |
| `Ctrl+F` | Cycle file type filter in Search Files |
| `Alt+1`..`Alt+9` | Quick-activate visible result 1..9 |
| `Ctrl+Shift+F` / `Ctrl+Shift+C` / `Ctrl+Shift+R` / `Ctrl+T` / `Ctrl+Return` / `Ctrl+Delete` / `Ctrl+E` / `Ctrl+W` / `Ctrl+Q` | Contextual action shortcuts routed to matching `ActionItem` |
