# Wincast Design System (`DESIGN.md`)

## 1. Visual Direction: *Luminous Fluent Glass & Precision Chrome*
Wincast is a native Windows 11 launcher built with Rust, Slint (`1.19`), and Win32/DWM Mica & Transient Acrylic (`DWMSBT_MAINWINDOW` / `DWMSBT_TRANSIENTWINDOW`). Its visual language unites **Windows 11 Fluent glass craft** (obsidian/porcelain translucency, luminous `1.5px` top specular accent line, `16px` rounded corners, left vertical selection indicator pills, category-coded gradient icon tiles) with **keyboard-first speed** (fixed-dimension canvas, `Alt 1–5` Favorites Dock, live data-backed Root Inspector, full-canvas AI panel, and instant Appearance personalization).

### Core Design Principles
- **Predictable geometry & optional Simple Mode**: In Full Mode, the window maintains a strictly **fixed size** chosen once in Settings (default **`920 × 580` logical px**)—opening the Favorites Dock, Live Inspector, File Search, Clipboard History, AI Canvas, or Settings subdivides or swaps content inside the exact same frame. In **Simple Mode** (*Settings → Appearance*), Root Search opens as a floating **`56px`** search bar anchored to the full preset's top edge and expands downward into a single-column list as you type (`640 × 440` / `720 × 480` / `820 × 540`) without ever shifting the search bar vertically.
- **Zero-flash instant open**: Cold launch spawns off-screen and cloaked (`DWMWA_CLOAK = TRUE`), and every wake/reopen keeps the window cloaked until Slint's first `RedrawRequested` frame is presented and latched by `DwmFlush()`—eliminating Win32/DWM gray backdrop flashes and full-window CPU opacity fades.
- **Brand-grounded personalization**: Ships with **6 curated Accent Presets** defaulting to Wincast's own **Fluent Sky (`#60CDFF` on Dark) / Cast Cobalt (`#0052A3` on Light)** matching the Aperture Pane brand mark, alongside Electric Indigo, Orchid Violet, Sunset Coral, Mint Emerald, and Monochrome. All ink tokens clear **WCAG 2.1 AA (`>= 4.5:1`)** across both Dark and Light glass.
- **Category-coded visual landmarks**: Every built-in command renders inside a crisp rounded gradient tile (`28 × 28px`, `8px` radius) with white vector iconography, while native Win32 app icons sit in aligned frosted cradles and copied hex colors render as live color swatches.
- **Software-renderer crispness**: Zero heavy Gaussian blurs or stacked drop shadows inside Slint (DWM owns backdrop blur and outer shadow). All chrome uses crisp `1px` hairlines, clean linear gradients, tactile keycaps, and `0%` idle-CPU conditional animations.

---

## 2. Fixed Window Presets & Spatial Grid

| Preset | Full Mode (logical px) | Simple Mode (collapsed → expanded) | Placement |
| :--- | :--- | :--- | :--- |
| **Compact** | `780 × 490` | `640 × 56` → `640 × 440` | Centered horizontally; top edge anchored to Full Mode center |
| **Default** | `920 × 580` | `720 × 56` → `720 × 480` | Centered horizontally; top edge anchored to Full Mode center |
| **Large** | `1040 × 640` | `820 × 56` → `820 × 540` | Centered horizontally; top edge anchored to Full Mode center |

### Internal Layout Rules
- **Root Search (Full Mode)**: `SearchBar (56px)` + optional `FavoritesDock (80px, empty query only)` + `53% ResultList` + `1px divider` + `47% Live PreviewPane` (toggleable in Settings → Appearance) + docked `FooterBar (44px)`.
- **Root Search (Simple Mode)**: Starts as a floating `SearchBar (56px)` with a quiet Settings trigger on the right; typing expands downward into a full-width single-column `ResultList` + docked `FooterBar (44px)` (hiding Favorites Dock, Live Preview Pane, and the Ask AI chip non-destructively). Sub-modes and Settings expand smoothly to Full Mode dimensions at the same top anchor.
- **Split-pane sub-modes** (Search Files, Clipboard History, Snippets, Quicklinks): Colored mode scope chip in `SearchBar` + optional category filter bar (`Clipboard`: `All / Text / Images / Colors / Links`) + persistent `53% / 47%` split list & inspector + docked `FooterBar (44px)`.
- **Full-Canvas AI Answer**: Entering a prompt in `Ask AI` (or pressing `Tab` with a query in Root) renders `AiPanel` across the full body canvas with model badge, streaming response, and one-click `Copy Answer` / `Paste to Active App` / `Regenerate` / `Clear` controls.
- **In-app Settings (`Ctrl+,`)**: Mounted inside the exact same fixed window (`46px` header + `186px` left sidebar with accent indicator & live version status + scrollable pane + `34px` bottom bar). Focus-loss auto-hide is paused while Settings is open.

### Spacing & Radius Tokens
- Outer window corner radius: `16px`
- Panel / card radius: `12px`
- Row selection pill radius: `9px` (`44px` Comfortable / `36px` Compact, `68px` calculator card, `28px` section header)
- Pill / button / filter chip radius: `8px`
- Tactile keycap radius: `5px`
- Action panel popover: `328px` wide, `12px` radius, selected target header, anchored `10px` from right edge and `8px` above `FooterBar`
- Floating pill toast: centered `12px` above `FooterBar`

---

## 3. Color Tokens (`ui/theme.slint`)

### Dark Mode (`dark_mode: true`)
| Token | Value | Role |
| :--- | :--- | :--- |
| `surface_window` | `rgba(19–20, 20–21, 26–27, 0.78 / 0.89 / 0.99)` | Acrylic / Mica / Solid window glass |
| `surface_pane` / `surface_footer` | `rgba(0, 0, 0, 0.14)` / `rgba(0, 0, 0, 0.24)` | Two-tone inspector & footer depth |
| `surface_elevated` | `rgba(27, 28, 36, 0.98)` | Action panel popover |
| `surface_card` | `rgba(255, 255, 255, 0.038)` | Stat strips, chips, and Settings cards |
| `accent` / `accent_2` (default Sky) | `#60CDFF` / `#388BFD` | Active indicator bars, toggles, AI highlights |
| `text_primary` / `secondary` / `muted` | `#F2F3F7` / `#A8ACB8` / `#848896` | Three-level WCAG AA luminance scale |
| `star_gold` / `status_green` / `destructive` | `#F5C451` / `#3DDC97` / `#FF7B7B` | Favorites, ready/success, destructive actions |

### Light Mode (`dark_mode: false`)
| Token | Value | Role |
| :--- | :--- | :--- |
| `surface_window` | `rgba(248, 249, 252, 0.82 / 0.92 / 0.99)` | Acrylic / Mica / Solid porcelain glass |
| `surface_pane` / `surface_footer` | `rgba(15, 23, 42, 0.025)` / `rgba(15, 23, 42, 0.04)` | Subtle structural pane separation |
| `surface_elevated` | `rgba(255, 255, 255, 0.98)` | Action panel popover |
| `accent` / `accent_2` (default Cobalt) | `#0052A3` / `#2563EB` | Active indicator bars, toggles, AI highlights |
| `text_primary` / `secondary` / `muted` | `#14151B` / `#474A57` / `#5C6070` | AA-verified dark ink on frosted porcelain |
| `star_gold` / `status_green` / `destructive` | `#CA8A04` / `#059669` / `#B42318` | Favorites, ready/success, destructive actions |

---

## 4. Typography
- **UI Sans**: `"Segoe UI Variable Text"`
- **Monospace** (calculator answers, keycaps, code snippets, metadata values): `"Cascadia Mono"`
- **Scale**:
  - Search input: `17.5px` Regular (`400`)
  - Inspector big metric (Calculator / Currency): `30px` SemiBold (`600`, monospace)
  - Calculator inline row answer: `22px` SemiBold (`600`, monospace)
  - Row title: `13.5px` Medium (`500`) / SemiBold (`600` selected)
  - Row subtitle & inspector body: `12px`–`12.5px` Regular (`400`)
  - Code preview & metadata: `11.5px` monospace
  - Keycaps, dock labels, badges: `9px`–`11px`

---

## 5. Keyboard Navigation Map (`AppWindow` Root `FocusScope`)

| Shortcut | Behavior |
| :--- | :--- |
| `Ctrl+,` | Toggle in-app Settings from any mode |
| `Esc` | Close Action Panel → Close Settings → Cancel AI stream → Close AI Canvas → Clear query → Pop folder scope → Return to Root → Dismiss |
| `Backspace` (empty query) | Pop folder scope (if scoped), else return to Root from sub-mode |
| `↑` / `↓` or `Ctrl+P` / `Ctrl+N` | Move selection up/down (wraps, scrolls accurately across dynamic density & section headers) |
| `PageUp` / `PageDown` | Jump selection by 5 rows |
| `Enter` | Execute primary action (or Copy Answer in AI Canvas) |
| `Tab` | Empty Root: open Ask AI · Typed Root: stream query directly to Ask AI · Folder in Files: drill into folder |
| `Ctrl+K` | Toggle Action Panel popover with selected target header |
| `Ctrl+F` | Cycle file type filter in Search Files |
| `Alt+1`..`Alt+5` | Empty Root with Dock: launch Dock favorite 1..5 · Typed query: quick-activate result 1..9 |
