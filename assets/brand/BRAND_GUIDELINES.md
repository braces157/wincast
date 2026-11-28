# WinCast — Logo & Brand Guidelines

## 1. The Logo
- **Idea:** **Aperture Pane** — a Windows 11 Fluent rounded-square pane split by a crisp 30° spotlight aperture emerging from a single focus core, uniting *Window*, *Cast*, and keyboard-first clarity in two flat geometric shapes.
- **Versions** (all pure geometric SVG paths, zero `<text>` font dependencies):
  - **Primary (Horizontal):** `masters/wincast-horizontal-color.svg` (light) · `masters/wincast-horizontal-dark.svg` (dark)
  - **Stacked:** `masters/wincast-stacked-color.svg` (light) · `masters/wincast-stacked-dark.svg` (dark)
  - **Symbol-only:** `masters/wincast-symbol-color.svg` (light) · `masters/wincast-symbol-dark.svg` (dark, irradiation-thinned)
  - **Wordmark-only:** `masters/wincast-wordmark-color.svg` · `masters/wincast-wordmark-dark.svg`
  - **Small-size & App Icon:** `masters/wincast-symbol-small-color.svg` · `masters/wincast-symbol-small-dark.svg` · `masters/wincast-app-icon.svg`
- **Ready-to-ship assets:**
  - **Windows `.ico`:** `windows/wincast-app.ico` (16/24/32/48/256 px), `windows/wincast-tray-dark-taskbar.ico` (white), `windows/wincast-tray-light-taskbar.ico` (obsidian)
  - **Web / PWA icons:** `web-icons/` (`favicon.ico`, PNG 16–512 px, `apple-touch-icon.png`, `maskable-512.png`, `site.webmanifest`, `head-snippet.html`)
  - **One-colour & PNG exports:** `variants/symbol/`, `variants/horizontal/`, `variants/stacked/`

## 2. Clear Space
Maintain a minimum clear zone of **1 × `c`** on all four sides, where **`c`** equals the diameter of the symbol's focus core (≈ 22% of symbol height). Never place text, window chrome, or borders inside this zone.

## 3. Minimum Size
| Version | Screen | Print | Notes |
| :--- | :--- | :--- | :--- |
| **Horizontal lockup** | `110 px` wide | `28 mm` wide | Below this, switch to symbol-only |
| **Stacked lockup** | `80 px` wide | `22 mm` wide | Best for square cards & badges |
| **Symbol (standard)** | `24 px` | `8 mm` | Use `masters/wincast-symbol-*.svg` |
| **Symbol (tray / favicon)** | `16 px` | — | Use `small` / `tray` cuts (wider cradle air gap & bolder core) |

## 4. Colour Palette
Aligned directly with [DESIGN.md](../../DESIGN.md) (*Quiet Obsidian & Frosted Porcelain*) and [ui/theme.slint](../../ui/theme.slint).

| Swatch | Role | HEX | RGB | Approx. CMYK |
| :--- | :--- | :--- | :--- | :--- |
| **Obsidian Ink** | Primary dark frame, wordmark (light mode), app-icon tile | `#18181C` | `24, 24, 28` | `14, 14, 0, 89` |
| **Cast Cobalt** | Focus core accent on light backgrounds (`7.6:1` on `#FFF`) | `#0052A3` | `0, 82, 163` | `100, 50, 0, 36` |
| **Fluent Sky** | Focus core accent on dark backgrounds (`10.9:1` on `#18181C`) | `#60CDFF` | `96, 205, 255` | `62, 20, 0, 0` |
| **Porcelain Surface** | Light UI/document backdrop | `#F6F7FA` | `246, 247, 250` | `2, 1, 0, 2` |
| **Pure White** | Reversed frame & wordmark on dark surfaces | `#FFFFFF` | `255, 255, 255` | `0, 0, 0, 0` |

**Approved background pairings:**
- **Light backgrounds (`#FFFFFF` / `#F6F7FA`):** `wincast-*-color.svg` (Obsidian + Cast Cobalt) or `-black.svg`
- **Dark backgrounds (`#18181C` / Acrylic dark):** `wincast-*-dark.svg` (irradiation-thinned White + Fluent Sky) or `wincast-symbol-white-thinned.svg`
- **Windows Taskbar / Start Menu / App Icon:** `wincast-app-icon.svg` / `windows/wincast-app.ico` (Obsidian squircle tile with White + Fluent Sky symbol)
- **Windows System Tray (16 px):** `wincast-tray-dark-taskbar.ico` on dark taskbar, `wincast-tray-light-taskbar.ico` on light taskbar

## 5. Typography
- **Wordmark:** Custom-constructed geometric sans paths (exact 15° `W` stems, optical overshoot, thinned horizontals). Always use the provided vector files — never retype `WinCast` in a stock font as a logo substitute.
- **Product UI & Docs:** `"Segoe UI"` (headings & body, native Windows 11 DirectWrite) and `"Cascadia Mono"` (shortcuts, calculator, code snippets).
- **Web fallback stack:** `"Segoe UI Variable", "Segoe UI", system-ui, -apple-system, sans-serif`.

## 6. Don'ts
Don't stretch, skew, or rotate the aperture angle (must cast upper-right at 45°) · don't add drop shadows, glows, or gradients to the flat master · don't swap focus-core colours outside Cast Cobalt / Fluent Sky / monochrome · don't place the light-mode Cobalt core on dark obsidian (use Fluent Sky instead) · don't use the standard symbol at 16 px when the small-size tray cut is available · don't alter the spacing or proportion between the symbol and wordmark.

## 7. Notes & Handover
- **Audit status:** All master SVGs pass `svg_audit.py` at `100/100` (zero `<text>`, zero rasters, zero filters, exact 30°/60°/90° geometry).
- **Trademark notice:** Perform an independent trademark and reverse-image check before public commercial release.
- **Master directory:** `d:\wincast\assets\brand\`
