use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[derive(Debug, Clone, Copy)]
struct Rgba {
    r: f64,
    g: f64,
    b: f64,
    a: f64,
}

impl Rgba {
    fn from_hex(hex: &str) -> Self {
        let s = hex.trim().trim_start_matches('#');
        assert_eq!(s.len(), 6, "expected 6-digit hex color, got {hex:?}");
        let r = u8::from_str_radix(&s[0..2], 16).expect("valid hex r") as f64 / 255.0;
        let g = u8::from_str_radix(&s[2..4], 16).expect("valid hex g") as f64 / 255.0;
        let b = u8::from_str_radix(&s[4..6], 16).expect("valid hex b") as f64 / 255.0;
        Self { r, g, b, a: 1.0 }
    }

    fn parse(token: &str) -> Self {
        let t = token.trim();
        if t.starts_with('#') {
            return Self::from_hex(t);
        }
        if let Some(inner) = t.strip_prefix("rgba(").and_then(|s| s.strip_suffix(')')) {
            let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
            assert_eq!(parts.len(), 4, "expected 4 rgba components in {t:?}");
            let r: f64 = parts[0].parse().expect("valid rgba r");
            let g: f64 = parts[1].parse().expect("valid rgba g");
            let b: f64 = parts[2].parse().expect("valid rgba b");
            let a: f64 = parts[3].parse().expect("valid rgba a");
            return Self {
                r: r / 255.0,
                g: g / 255.0,
                b: b / 255.0,
                a,
            };
        }
        panic!("unsupported Slint color literal: {t:?}");
    }

    fn over(self, backdrop: Self) -> Self {
        let inv = 1.0 - self.a;
        Self {
            r: self.r * self.a + backdrop.r * inv,
            g: self.g * self.a + backdrop.g * inv,
            b: self.b * self.a + backdrop.b * inv,
            a: 1.0,
        }
    }

    fn relative_luminance(self) -> f64 {
        fn lin(c: f64) -> f64 {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    fn contrast_ratio(self, other: Self) -> f64 {
        let l1 = self.relative_luminance();
        let l2 = other.relative_luminance();
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }
}

fn extract_theme_property<'a>(theme_src: &'a str, prop_name: &str) -> &'a str {
    let needle = format!("out property <color> {prop_name}:");
    let start = theme_src
        .find(&needle)
        .unwrap_or_else(|| panic!("missing Theme property {prop_name} in ui/theme.slint"))
        + needle.len();
    let rest = &theme_src[start..];
    let end = rest
        .find(';')
        .unwrap_or_else(|| panic!("unterminated Theme property {prop_name}"));
    rest[..end].trim()
}

fn extract_color_literals(expr: &str) -> Vec<Rgba> {
    let bytes = expr.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' && i + 7 <= bytes.len() {
            let candidate = &expr[i..i + 7];
            if candidate[1..].bytes().all(|b| b.is_ascii_hexdigit()) {
                out.push(Rgba::from_hex(candidate));
                i += 7;
                continue;
            }
        } else if expr[i..].starts_with("rgba(")
            && let Some(close) = expr[i..].find(')')
        {
            out.push(Rgba::parse(&expr[i..=i + close]));
            i += close + 1;
            continue;
        }
        i += 1;
    }
    out
}

fn parse_dark_light_pair(theme_src: &str, prop_name: &str) -> (Rgba, Rgba) {
    let expr = extract_theme_property(theme_src, prop_name);
    let colors = extract_color_literals(expr);
    assert_eq!(
        colors.len(),
        2,
        "expected exactly 2 colors (dark, light) for Theme.{prop_name}, got {}: {expr}",
        colors.len()
    );
    (colors[0], colors[1])
}

#[test]
fn theme_tokens_meet_wcag_aa_contrast_and_brand_palette() {
    let theme_src =
        fs::read_to_string(repo_root().join("ui/theme.slint")).expect("read ui/theme.slint");

    let surfaces = extract_color_literals(extract_theme_property(&theme_src, "surface_window"));
    assert_eq!(
        surfaces.len(),
        6,
        "surface_window must define 3 dark + 3 light glass tokens"
    );
    let dark_surfaces = &surfaces[0..3];
    let light_surfaces = &surfaces[3..6];

    let dark_backdrops = [Rgba::from_hex("#101218"), Rgba::from_hex("#222633")];
    let light_backdrops = [Rgba::from_hex("#FFFFFF"), Rgba::from_hex("#DCE2EC")];

    for prop in [
        "text_primary",
        "text_secondary",
        "text_muted",
        "destructive",
    ] {
        let (dark_fg, light_fg) = parse_dark_light_pair(&theme_src, prop);
        for &surf in dark_surfaces {
            for &bg in &dark_backdrops {
                let comp = surf.over(bg);
                let ratio = dark_fg.contrast_ratio(comp);
                assert!(
                    ratio >= 4.5,
                    "WCAG AA failure in Dark mode: Theme.{prop} contrast {ratio:.2}:1 < 4.5:1"
                );
            }
        }
        for &surf in light_surfaces {
            for &bg in &light_backdrops {
                let comp = surf.over(bg);
                let ratio = light_fg.contrast_ratio(comp);
                assert!(
                    ratio >= 4.5,
                    "WCAG AA failure in Light mode: Theme.{prop} contrast {ratio:.2}:1 < 4.5:1"
                );
            }
        }
    }

    let (dark_sel_bg, light_sel_bg) = parse_dark_light_pair(&theme_src, "row_selected_bg");
    for prop in ["text_selected_primary", "text_selected_secondary"] {
        let (dark_fg, light_fg) = parse_dark_light_pair(&theme_src, prop);
        for &surf in dark_surfaces {
            for &bg in &dark_backdrops {
                let comp = dark_sel_bg.over(surf.over(bg));
                let ratio = dark_fg.contrast_ratio(comp);
                assert!(
                    ratio >= 4.5,
                    "WCAG AA failure in Dark selected row: Theme.{prop} {ratio:.2}:1 < 4.5:1"
                );
            }
        }
        for &surf in light_surfaces {
            for &bg in &light_backdrops {
                let comp = light_sel_bg.over(surf.over(bg));
                let ratio = light_fg.contrast_ratio(comp);
                assert!(
                    ratio >= 4.5,
                    "WCAG AA failure in Light selected row: Theme.{prop} {ratio:.2}:1 < 4.5:1"
                );
            }
        }
    }

    // Each mode lists presets 1 through 5 before the default (0).
    let accents = extract_color_literals(extract_theme_property(&theme_src, "accent"));
    assert_eq!(
        accents.len(),
        12,
        "Theme.accent must define 6 dark + 6 light presets"
    );
    let dark_accents = &accents[0..6];
    let light_accents = &accents[6..12];

    let fluent_sky = Rgba::from_hex("#60CDFF");
    let cast_cobalt = Rgba::from_hex("#0052A3");
    let obsidian = Rgba::from_hex("#18181C");
    let white = Rgba::from_hex("#FFFFFF");
    assert!(
        (dark_accents[5].r - fluent_sky.r).abs() < 1e-6
            && (dark_accents[5].g - fluent_sky.g).abs() < 1e-6
            && (dark_accents[5].b - fluent_sky.b).abs() < 1e-6,
        "Default dark accent must be Fluent Sky (#60CDFF)"
    );
    assert!(
        (light_accents[5].r - cast_cobalt.r).abs() < 1e-6
            && (light_accents[5].g - cast_cobalt.g).abs() < 1e-6
            && (light_accents[5].b - cast_cobalt.b).abs() < 1e-6,
        "Default light accent must be Cast Cobalt (#0052A3)"
    );
    assert!(
        fluent_sky.contrast_ratio(obsidian) >= 7.0,
        "Fluent Sky (#60CDFF) on Obsidian (#18181C) must clear WCAG AAA (actual ~9.83:1)"
    );
    assert!(
        cast_cobalt.contrast_ratio(white) >= 7.0,
        "Cast Cobalt (#0052A3) on White (#FFFFFF) must clear WCAG AAA (actual ~7.71:1)"
    );

    let (dark_accent_fg, light_accent_fg) = parse_dark_light_pair(&theme_src, "accent_text_on");

    for (idx, &acc) in dark_accents.iter().enumerate() {
        let btn_ratio = dark_accent_fg.contrast_ratio(acc);
        assert!(
            btn_ratio >= 4.5,
            "Dark accent preset branch {idx}: accent_text_on contrast {btn_ratio:.2}:1 < 4.5:1"
        );
        for &surf in dark_surfaces {
            let ui_ratio = acc.contrast_ratio(surf.over(dark_backdrops[1]));
            assert!(
                ui_ratio >= 3.0,
                "Dark accent preset branch {idx}: UI contrast {ui_ratio:.2}:1 < 3.0:1"
            );
        }
    }
    for (idx, &acc) in light_accents.iter().enumerate() {
        let btn_ratio = light_accent_fg.contrast_ratio(acc);
        assert!(
            btn_ratio >= 4.5,
            "Light accent preset branch {idx}: accent_text_on contrast {btn_ratio:.2}:1 < 4.5:1"
        );
        for &surf in light_surfaces {
            let ui_ratio = acc.contrast_ratio(surf.over(light_backdrops[1]));
            assert!(
                ui_ratio >= 3.0,
                "Light accent preset branch {idx}: UI contrast {ui_ratio:.2}:1 < 3.0:1"
            );
        }
    }
}

fn collect_files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()));
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "target" | ".git" | "node_modules" | ".agents") {
                continue;
            }
            collect_files(&path, ext, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some(ext) {
            out.push(path);
        }
    }
}

#[test]
fn slint_ui_uses_theme_tokens_and_preserves_software_renderer_budget() {
    let root = repo_root();
    let theme_src = fs::read_to_string(root.join("ui/theme.slint")).expect("read ui/theme.slint");
    assert!(theme_src.contains(r#"out property <string> font_sans: "Segoe UI Variable Text";"#));
    assert!(theme_src.contains(r#"out property <string> font_mono: "Cascadia Mono";"#));
    assert!(theme_src.contains("out property <length> search_bar_height: 56px;"));

    let mut slint_files = Vec::new();
    collect_files(&root.join("ui"), "slint", &mut slint_files);
    assert!(!slint_files.is_empty());

    let mut drop_shadow_files = BTreeSet::new();
    for path in slint_files {
        let rel = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let src = fs::read_to_string(&path).expect("read slint file");

        if rel != "ui/theme.slint" {
            assert!(
                !src.contains("font-family: \""),
                "{rel} hardcodes a font-family string; use Theme.font_sans or Theme.font_mono"
            );
        }
        assert!(
            !src.contains("iteration-count: -1"),
            "{rel} contains an infinite animation loop (violates 0% idle CPU invariant)"
        );
        if src.contains("drop-shadow-") {
            drop_shadow_files.insert(rel);
        }
    }

    // DWM draws the outer window shadow.
    assert!(
        drop_shadow_files
            .iter()
            .all(|p| p == "ui/components/action_panel.slint"),
        "unexpected Slint drop-shadow outside floating Action Panel overlay: {drop_shadow_files:?}"
    );
}

#[test]
fn brand_master_svgs_pass_flat_vector_and_palette_audit() {
    let root = repo_root();
    let masters_dir = root.join("assets/brand/masters");
    let mut svgs = Vec::new();
    collect_files(&masters_dir, "svg", &mut svgs);
    assert!(
        svgs.len() >= 10,
        "expected brand master SVGs under assets/brand/masters"
    );

    let allowed_hexes: BTreeSet<&str> = ["#18181C", "#0052A3", "#60CDFF", "#FFFFFF"]
        .into_iter()
        .collect();

    for path in svgs {
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap();
        let src = fs::read_to_string(&path).expect("read master svg");
        let lower = src.to_ascii_lowercase();

        for forbidden in [
            "<text",
            "<filter",
            "<fegaussianblur",
            "<fedropshadow",
            "<lineargradient",
            "<radialgradient",
            "<image",
            "drop-shadow",
        ] {
            assert!(
                !lower.contains(forbidden),
                "brand master {file_name} must be flat geometric vector (found {forbidden})"
            );
        }

        let bytes = src.as_bytes();
        let mut i = 0;
        let mut used_hexes = BTreeSet::new();
        while i + 7 <= bytes.len() {
            if bytes[i] == b'#' && src[i + 1..i + 7].bytes().all(|b| b.is_ascii_hexdigit()) {
                let hex = src[i..i + 7].to_ascii_uppercase();
                assert!(
                    allowed_hexes.contains(hex.as_str()),
                    "brand master {file_name} uses unapproved color {hex}; allowed: {allowed_hexes:?}"
                );
                used_hexes.insert(hex);
                i += 7;
            } else {
                i += 1;
            }
        }

        if file_name.contains("-dark.svg") || file_name == "wincast-app-icon.svg" {
            assert!(
                !used_hexes.contains("#0052A3"),
                "dark brand master {file_name} must not place light-mode Cast Cobalt (#0052A3) on dark surfaces"
            );
        }
        if file_name.contains("-color.svg") {
            assert!(
                !used_hexes.contains("#60CDFF"),
                "light brand master {file_name} must use Cast Cobalt (#0052A3), not dark-mode Fluent Sky (#60CDFF)"
            );
        }
    }
}

/// Symbols are outlines in one color, and none is left behind when its last user goes away.
#[test]
fn symbols_are_plain_outlines_and_all_in_use() {
    let root = repo_root();
    let read = |path: &Path| fs::read_to_string(path).expect("read source file");
    let table_path = root.join("src/ui_bridge/symbols.rs");
    let table = read(&table_path);

    let mut sources = Vec::new();
    collect_files(&root.join("src"), "rs", &mut sources);
    collect_files(&root.join("ui"), "slint", &mut sources);
    let code: String = sources
        .iter()
        .filter(|path| **path != table_path)
        .map(|path| read(path))
        .collect();

    let mut icons = Vec::new();
    collect_files(&root.join("assets/icons"), "svg", &mut icons);
    assert!(icons.len() > 150, "expected the symbols under assets/icons");
    for icon in icons {
        let svg = read(&icon);
        let tags: BTreeSet<&str> = svg
            .split('<')
            .skip(1)
            .filter_map(|tag| tag.split([' ', '>', '/']).find(|name| !name.is_empty()))
            .collect();
        assert_eq!(tags, BTreeSet::from(["path", "svg"]), "{}", icon.display());

        let library = icon.parent().and_then(Path::file_name).unwrap();
        let file = Path::new(library).join(icon.file_stem().unwrap());
        let file = file.to_string_lossy().replace('\\', "/");
        assert!(
            table.contains(&format!("\"{file}\"")) || code.contains(&format!("icons/{file}.svg\"")),
            "assets/icons/{file}.svg is not used"
        );
    }

    let rows = table.lines().filter(|line| {
        line.starts_with("    \"") && (line.contains("\"fluent/") || line.contains("\"phosphor/"))
    });
    for name in rows.map(|row| row.split('"').nth(1).unwrap()) {
        assert!(
            code.contains(&format!("\"{name}\"")),
            "the symbol {name} is not used"
        );
    }
}

#[test]
fn brand_windows_and_web_assets_exist() {
    let root = repo_root();

    let rc = fs::read_to_string(root.join("assets/app.rc")).expect("read assets/app.rc");
    for line in rc.lines() {
        if let Some(first) = line.find('"')
            && let Some(second) = line[first + 1..].find('"')
        {
            let rel = &line[first + 1..first + 1 + second];
            let target = root.join("assets").join(rel);
            assert!(
                target.is_file(),
                "assets/app.rc references missing file: {}",
                target.display()
            );
        }
    }

    let manifest_path = root.join("assets/brand/web-icons/site.webmanifest");
    let manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&manifest_path).expect("read site.webmanifest"))
            .expect("valid site.webmanifest json");
    for icon in manifest["icons"].as_array().expect("manifest icons array") {
        let src = icon["src"]
            .as_str()
            .expect("icon src")
            .trim_start_matches('/');
        let target = root.join("assets/brand/web-icons").join(src);
        assert!(
            target.is_file(),
            "site.webmanifest references missing icon: {}",
            target.display()
        );
    }
}

fn read_module_sources(root: &Path, module_rel: &str) -> String {
    let single = root.join(format!("{module_rel}.rs"));
    let dir = root.join(module_rel);
    let mut combined = String::new();
    if single.is_file() {
        combined.push_str(&fs::read_to_string(&single).unwrap_or_else(|e| {
            panic!("read {}: {e}", single.display());
        }));
    }
    if dir.is_dir() {
        let mut files = Vec::new();
        collect_files(&dir, "rs", &mut files);
        files.sort();
        for file in files {
            combined.push('\n');
            combined.push_str(&fs::read_to_string(&file).unwrap_or_else(|e| {
                panic!("read {}: {e}", file.display());
            }));
        }
    }
    assert!(
        !combined.is_empty(),
        "expected module source file or directory at {module_rel}"
    );
    combined
}

#[test]
fn dwm_zero_flash_uncloak_contract_is_present() {
    let root = repo_root();
    let host_src = read_module_sources(&root, "src/platform/window_host");
    let main_src = read_module_sources(&root, "src/main");

    assert!(
        host_src.contains("DWMWA_CLOAK"),
        "window_host must maintain DWMWA_CLOAK support"
    );
    assert!(
        host_src.contains("DwmFlush()"),
        "window_host must latch frame presentation via DwmFlush()"
    );
    assert!(
        main_src.contains("take_pending_uncloak") && main_src.contains("uncloak_if_open"),
        "main must uncloak only after frame presentation"
    );
}

#[test]
fn accent_preset_bounds_stay_synced_across_theme_settings_and_ui() {
    let root = repo_root();
    let theme_src = fs::read_to_string(root.join("ui/theme.slint")).expect("read ui/theme.slint");
    let settings_src = read_module_sources(&root, "src/core/settings");
    let settings_ui_src = read_module_sources(&root, "src/settings_ui");
    let appearance_src =
        fs::read_to_string(root.join("ui/components/settings_appearance_tab.slint"))
            .expect("read settings_appearance_tab.slint");

    let accent_count = extract_color_literals(extract_theme_property(&theme_src, "accent")).len();
    assert_eq!(
        accent_count % 2,
        0,
        "Theme.accent must have equal dark and light preset counts"
    );
    let max_idx = (accent_count / 2) - 1;

    assert!(
        settings_src.contains(&format!("accent_preset > {max_idx}")),
        "src/core/settings clamp bound drifted from ui/theme.slint (expected max index {max_idx})"
    );
    assert!(
        settings_ui_src.contains(&format!(".min({max_idx})"))
            && settings_ui_src.contains(&format!(".clamp(0, {max_idx})")),
        "src/settings_ui clamp bounds drifted from ui/theme.slint (expected max index {max_idx})"
    );
    for idx in 0..=max_idx {
        assert!(
            appearance_src.contains(&format!("accent_preset == {idx}")),
            "settings_appearance_tab.slint missing swatch for accent_preset == {idx}"
        );
    }
}

#[test]
fn markdown_docs_have_valid_relative_links_and_no_machine_paths() {
    let root = repo_root();
    let mut md_files = Vec::new();
    collect_files(&root, "md", &mut md_files);

    for path in md_files {
        let rel = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let src = fs::read_to_string(&path).expect("read markdown file");
        let lower = src.to_ascii_lowercase();

        assert!(
            !lower.contains("d:\\") && !lower.contains("c:\\users\\"),
            "{rel} contains a hardcoded local machine path"
        );

        let base_dir = path.parent().unwrap();
        let mut rest = src.as_str();
        while let Some(open) = rest.find("](") {
            rest = &rest[open + 2..];
            if let Some(close) = rest.find(')') {
                let target = rest[..close].split('#').next().unwrap().trim();
                if !target.is_empty()
                    && !target.starts_with("http://")
                    && !target.starts_with("https://")
                    && !target.starts_with("mailto:")
                {
                    assert!(
                        base_dir.join(target).exists(),
                        "{rel} has broken relative markdown link: {target}"
                    );
                }
                rest = &rest[close + 1..];
            } else {
                break;
            }
        }

        for attr in ["src=\"", "srcset=\""] {
            let mut cursor = src.as_str();
            while let Some(idx) = cursor.find(attr) {
                cursor = &cursor[idx + attr.len()..];
                if let Some(end) = cursor.find('"') {
                    let target = cursor[..end].trim();
                    if !target.is_empty()
                        && !target.starts_with("http://")
                        && !target.starts_with("https://")
                    {
                        assert!(
                            base_dir.join(target).exists(),
                            "{rel} has broken HTML asset path: {target}"
                        );
                    }
                    cursor = &cursor[end + 1..];
                } else {
                    break;
                }
            }
        }
    }
}
