use std::collections::VecDeque;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow};

use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext, ResultItem,
    ViewMode,
};
use crate::platform::launch::open_on_monitor;
use crate::providers::Provider;

static ENTROPY_COUNTER: AtomicU64 = AtomicU64::new(1);

const SECRET_CAPACITY: usize = 16;

#[derive(Default)]
pub struct UtilitiesProvider {
    secrets: Mutex<VecDeque<(String, String)>>,
}

enum CopyKind {
    Color,
    Password,
    Uuid,
    Timestamp,
}

impl UtilitiesProvider {
    pub fn new() -> Self {
        Self::default()
    }

    fn remember_password(&self, password: &str) -> String {
        let id = format!("util:secret:{}", generate_uuid_v4());
        let mut secrets = self.secrets.lock().unwrap_or_else(|e| e.into_inner());
        if secrets.len() == SECRET_CAPACITY {
            secrets.pop_front();
        }
        secrets.push_back((id.clone(), password.to_owned()));
        id
    }
    fn copy_item(
        &self,
        kind: CopyKind,
        label: &str,
        title: String,
        subtitle: String,
        score: i64,
        keywords: &[&str],
    ) -> ResultItem {
        let (badge, icon) = match kind {
            CopyKind::Color => ("Color", "theme"),
            CopyKind::Password => ("Utility", "lock"),
            CopyKind::Uuid => ("Utility", "snippets"),
            CopyKind::Timestamp => ("Utility", "calculator"),
        };
        let id = match kind {
            CopyKind::Password => self.remember_password(&title),
            _ => format!("util:copy:{title}"),
        };
        ResultItem {
            id,
            provider_id: self.id(),
            title,
            subtitle,
            badge: badge.into(),
            icon: IconSource::Symbol(icon.into()),
            score,
            preview: PreviewContent::None,
            actions: vec![
                ActionItem::new("copy", format!("Copy {label}"), "Enter"),
                ActionItem::new("paste", format!("Paste {label}"), "Ctrl+Enter"),
            ],
            keywords: keywords.iter().map(|s| (*s).into()).collect(),
        }
    }
}

impl Provider for UtilitiesProvider {
    fn id(&self) -> &'static str {
        "utilities"
    }

    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(mode, ViewMode::Root)
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if !matches!(ctx.mode, ViewMode::Root) || ctx.is_cancelled() {
            return Vec::new();
        }
        let raw = ctx.query.trim();
        if raw.len() < 2 {
            return Vec::new();
        }
        let lower = raw.to_ascii_lowercase();
        let mut results = Vec::new();

        if let Some(url) = detect_direct_url(raw) {
            results.push(ResultItem {
                id: format!("util:url:{url}"),
                provider_id: self.id(),
                title: format!("Open {url}"),
                subtitle: "Open URL directly in default browser".into(),
                badge: "URL".into(),
                icon: IconSource::Symbol("quicklinks".into()),
                score: 18_000,
                preview: PreviewContent::None,
                actions: vec![
                    ActionItem::new("open_url", "Open in Browser", "Enter"),
                    ActionItem::new("copy", "Copy URL", "Ctrl+Shift+C"),
                ],
                keywords: vec!["url".into(), "open".into(), "web".into()],
            });
        } else if is_direct_windows_path(raw) {
            let path_exists = !raw.starts_with(r"\\") && Path::new(raw).exists();
            results.push(ResultItem {
                id: format!("util:path:{raw}"),
                provider_id: self.id(),
                title: format!("Open {raw}"),
                subtitle: if path_exists {
                    "Open existing path in File Explorer".into()
                } else {
                    "Open path in File Explorer".into()
                },
                badge: "Path".into(),
                icon: IconSource::Symbol("files".into()),
                score: 18_000,
                preview: PreviewContent::None,
                actions: vec![
                    ActionItem::new("open_path", "Open in Explorer", "Enter"),
                    ActionItem::new("copy", "Copy Path", "Ctrl+Shift+C"),
                ],
                keywords: vec!["path".into(), "folder".into(), "explorer".into()],
            });
        }

        if let Some((r, g, b)) = parse_color(raw) {
            let hex = format!("#{r:02X}{g:02X}{b:02X}");
            let rgb = format!("rgb({r}, {g}, {b})");
            let (h, s, l) = rgb_to_hsl(r, g, b);
            let hsl = format!("hsl({h}, {s}%, {l}%)");
            let mut color = self.copy_item(
                CopyKind::Color,
                "HEX",
                hex.clone(),
                format!("{rgb}  ·  {hsl}"),
                26_000,
                &["color", "hex", "rgb", "hsl"],
            );
            color.actions.push(ActionItem::new(
                "copy_rgb",
                format!("Copy {rgb}"),
                "Ctrl+Shift+C",
            ));
            results.push(color);
            results.push(self.copy_item(
                CopyKind::Color,
                "RGB",
                rgb,
                format!("RGB conversion of {hex}"),
                24_000,
                &["rgb", "color"],
            ));
            results.push(self.copy_item(
                CopyKind::Color,
                "HSL",
                hsl,
                format!("HSL conversion of {hex}"),
                23_000,
                &["hsl", "color"],
            ));
        }

        if matches!(lower.as_str(), "uuid" | "guid" | "uuid4" | "uuidv4" | "uui") {
            results.push(self.copy_item(
                CopyKind::Uuid,
                "UUID",
                generate_uuid_v4(),
                "Generate random UUID v4 · Enter to copy".into(),
                16_000,
                &["uuid", "guid", "random"],
            ));
        }

        if let Some(len) = parse_password_query(&lower) {
            results.push(self.copy_item(
                CopyKind::Password,
                "Password",
                generate_password(len),
                format!("Strong {len}-char password · Enter to copy"),
                16_000,
                &["password", "pass", "secret", "random"],
            ));
        }

        if matches!(lower.as_str(), "timestamp" | "epoch" | "unix" | "now")
            || ("timestamp".starts_with(&lower) && lower.len() >= 4)
        {
            let secs = now_unix_secs();
            let iso = format_unix_utc(secs);
            results.push(self.copy_item(
                CopyKind::Timestamp,
                "Unix Timestamp",
                secs.to_string(),
                format!("Current Unix timestamp · {iso}"),
                15_000,
                &["timestamp", "unix", "epoch", "time"],
            ));
            results.push(self.copy_item(
                CopyKind::Timestamp,
                "ISO-8601",
                iso,
                "Current ISO-8601 UTC timestamp".into(),
                14_500,
                &["iso", "timestamp", "utc"],
            ));
        } else if let Some(iso) = parse_unix_timestamp_input(raw) {
            results.push(self.copy_item(
                CopyKind::Timestamp,
                "UTC Date",
                iso,
                format!("UTC date for Unix timestamp {raw}"),
                19_000,
                &["timestamp", "date", "unix"],
            ));
        }

        results
    }

    fn execute(&self, item_id: &str, action_id: &str, env: &ExecEnv) -> Result<ExecOutcome> {
        for (prefix, toast) in [("util:url:", "Copied URL"), ("util:path:", "Copied path")] {
            if let Some(target) = item_id.strip_prefix(prefix) {
                if action_id == "copy" {
                    return Ok(ExecOutcome::CopyAndToast {
                        text: target.to_owned(),
                        toast: toast.into(),
                    });
                }
                open_on_monitor(target, env.target_monitor)?;
                return Ok(ExecOutcome::Hide);
            }
        }
        if item_id.starts_with("util:secret:") {
            let text = self
                .secrets
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .find(|(id, _)| id == item_id)
                .map(|(_, password)| password.clone())
                .ok_or_else(|| anyhow!("Password expired. Generate a new one."))?;
            return Ok(if action_id == "paste" {
                ExecOutcome::PasteText(text)
            } else {
                ExecOutcome::CopyAndToast {
                    text,
                    toast: "Copied password".into(),
                }
            });
        }
        if let Some(val) = item_id.strip_prefix("util:copy:") {
            if action_id == "copy_rgb"
                && let Some((r, g, b)) = parse_color(val)
            {
                let rgb = format!("rgb({r}, {g}, {b})");
                return Ok(ExecOutcome::CopyAndToast {
                    text: rgb.clone(),
                    toast: format!("Copied {rgb}"),
                });
            }
            return match action_id {
                "paste" => Ok(ExecOutcome::PasteText(val.to_string())),
                _ => Ok(ExecOutcome::CopyAndToast {
                    text: val.to_string(),
                    toast: format!("Copied {val}"),
                }),
            };
        }
        Err(anyhow!("Unknown utility item: {item_id}"))
    }
}

fn detect_direct_url(raw: &str) -> Option<String> {
    if raw.contains(char::is_whitespace) {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(raw.to_string());
    }
    if lower.starts_with("localhost:") && lower.len() > "localhost:".len() {
        return Some(format!("http://{raw}"));
    }
    if lower.starts_with("www.") && lower.len() > 6 && lower.contains('.') {
        return Some(format!("https://{raw}"));
    }
    None
}

fn is_direct_windows_path(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || raw.starts_with(r"\\")
}

fn parse_password_query(lower: &str) -> Option<usize> {
    if lower == "pass" || lower == "password" || lower == "pw" {
        return Some(20);
    }
    for prefix in ["pass ", "password ", "pw "] {
        if let Some(rest) = lower.strip_prefix(prefix)
            && let Ok(n) = rest.trim().parse::<usize>()
        {
            return Some(n.clamp(8, 64));
        }
    }
    None
}

fn random_bytes_32() -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    let seq = ENTROPY_COUNTER.fetch_add(1, Ordering::Relaxed);
    h.update(&seq.to_le_bytes());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    h.update(&nanos.to_le_bytes());
    h.update(&std::process::id().to_le_bytes());
    for _ in 0..4 {
        let mut s = RandomState::new().build_hasher();
        s.write_u64(seq);
        h.update(&s.finish().to_le_bytes());
    }
    *h.finalize().as_bytes()
}

pub fn generate_uuid_v4() -> String {
    let mut b = [0u8; 16];
    b.copy_from_slice(&random_bytes_32()[..16]);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

pub fn generate_password(len: usize) -> String {
    const ALPHABET: &[u8] =
        b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!@#$%&*-_+=?";
    let mut out = String::with_capacity(len);
    while out.len() < len {
        for byte in random_bytes_32() {
            if out.len() >= len {
                break;
            }
            out.push(ALPHABET[(byte as usize) % ALPHABET.len()] as char);
        }
    }
    out
}

pub fn parse_color(raw: &str) -> Option<(u8, u8, u8)> {
    let s = raw.trim();
    if s.len() > 64 {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            return Some((r, g, b));
        }
        if hex.len() == 3 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            return Some((r, g, b));
        }
    }
    let lower = s.to_ascii_lowercase();
    if let Some(inner) = lower.strip_prefix("rgb(").and_then(|t| t.strip_suffix(')')) {
        let nums: Vec<u8> = inner
            .split(',')
            .map(|p| p.trim().parse::<u8>().ok())
            .collect::<Option<Vec<u8>>>()?;
        if nums.len() == 3 {
            return Some((nums[0], nums[1], nums[2]));
        }
    }
    if let Some(inner) = lower.strip_prefix("hsl(").and_then(|t| t.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() == 3 {
            let h: f64 = parts[0].trim_end_matches("deg").parse().ok()?;
            let sat: f64 = parts[1].trim_end_matches('%').parse().ok()?;
            let lig: f64 = parts[2].trim_end_matches('%').parse().ok()?;
            return Some(hsl_to_rgb(h, sat.clamp(0.0, 100.0), lig.clamp(0.0, 100.0)));
        }
    }
    None
}

pub fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (u16, u8, u8) {
    let rf = r as f64 / 255.0;
    let gf = g as f64 / 255.0;
    let bf = b as f64 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d < 1e-6 {
        return (0, 0, (l * 100.0).round() as u8);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let mut h = if (max - rf).abs() < 1e-6 {
        (gf - bf) / d + if gf < bf { 6.0 } else { 0.0 }
    } else if (max - gf).abs() < 1e-6 {
        (bf - rf) / d + 2.0
    } else {
        (rf - gf) / d + 4.0
    };
    h *= 60.0;
    (
        (h.round() as i32).rem_euclid(360) as u16,
        (s * 100.0).round() as u8,
        (l * 100.0).round() as u8,
    )
}

fn hsl_to_rgb(h_deg: f64, s_pct: f64, l_pct: f64) -> (u8, u8, u8) {
    let h = h_deg.rem_euclid(360.0) / 360.0;
    let s = s_pct / 100.0;
    let l = l_pct / 100.0;
    if s < 1e-6 {
        let v = (l * 255.0).round() as u8;
        return (v, v, v);
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue2rgb = |mut t: f64| {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            return p + (q - p) * 6.0 * t;
        }
        if t < 0.5 {
            return q;
        }
        if t < 2.0 / 3.0 {
            return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
        }
        p
    };
    (
        (hue2rgb(h + 1.0 / 3.0) * 255.0).round() as u8,
        (hue2rgb(h) * 255.0).round() as u8,
        (hue2rgb(h - 1.0 / 3.0) * 255.0).round() as u8,
    )
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn parse_unix_timestamp_input(raw: &str) -> Option<String> {
    if !(raw.len() == 10 || raw.len() == 13) || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val = raw.parse::<i64>().ok()?;
    let secs = if raw.len() == 13 { val / 1000 } else { val };
    if !(946_684_800..=4_102_444_800).contains(&secs) {
        return None;
    }
    Some(format_unix_utc(secs))
}

pub fn format_unix_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    // Howard Hinnant civil-from-days algorithm
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02}:{sec:02} UTC")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_rgb_hsl_and_converts() {
        assert_eq!(parse_color("#ff5733"), Some((255, 87, 51)));
        assert_eq!(parse_color("#0f8"), Some((0, 255, 136)));
        assert_eq!(parse_color("rgb(16, 32, 48)"), Some((16, 32, 48)));
        assert_eq!(parse_color("hsl(0, 100%, 50%)"), Some((255, 0, 0)));
        assert_eq!(parse_color("not-a-color"), None);
    }

    #[test]
    fn generates_valid_uuid_v4_and_passwords() {
        let u1 = generate_uuid_v4();
        let u2 = generate_uuid_v4();
        assert_eq!(u1.len(), 36);
        assert_eq!(u1.as_bytes()[14], b'4');
        assert_ne!(u1, u2);
        assert_eq!(generate_password(24).len(), 24);
    }

    #[test]
    fn formats_unix_timestamp_accurately() {
        assert_eq!(format_unix_utc(1_700_000_000), "2023-11-14 22:13:20 UTC");
        assert_eq!(
            parse_unix_timestamp_input("1700000000").as_deref(),
            Some("2023-11-14 22:13:20 UTC")
        );
    }

    fn context(raw: &str) -> QueryContext {
        use std::sync::Arc;
        QueryContext {
            query: raw.into(),
            raw_query: raw.into(),
            mode: ViewMode::Root,
            generation: 1,
            cancel_gen: Arc::new(AtomicU64::new(1)),
            prefs: Default::default(),
        }
    }

    #[test]
    fn color_and_timestamp_actions_keep_their_payloads_and_order() {
        let provider = UtilitiesProvider::new();
        let items = provider.query(&context("#ff0000"));
        assert_eq!(
            items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            [
                "util:copy:#FF0000",
                "util:copy:rgb(255, 0, 0)",
                "util:copy:hsl(0, 100%, 50%)"
            ]
        );
        assert_eq!(items[0].actions[2].id, "copy_rgb");
        let items = provider.query(&context("timestamp"));
        assert_eq!(items.len(), 2);
        for item in items {
            assert_eq!(item.id, format!("util:copy:{}", item.title));
            assert_eq!(item.actions[1].id, "paste");
        }
    }

    #[test]
    fn password_ids_are_opaque_bounded_and_resolve_the_selected_secret() {
        use crate::core::storage::Storage;
        use std::sync::Arc;
        let provider = UtilitiesProvider::new();
        let ctx = context("pw 32");
        let env = ExecEnv::new(
            0,
            Arc::new(Mutex::new(Storage::open_in_memory().unwrap())),
            std::env::temp_dir(),
        );
        let item = provider.query(&ctx).remove(0);
        assert!(item.id.starts_with("util:secret:"));
        assert!(!item.id.contains(&item.title));
        for _ in 1..SECRET_CAPACITY {
            assert_ne!(provider.query(&ctx)[0].id, item.id);
        }
        assert!(matches!(provider.execute(&item.id, "copy", &env).unwrap(),
            ExecOutcome::CopyAndToast { text, toast } if text == item.title && !toast.contains(&text)));
        assert!(matches!(provider.execute(&item.id, "paste", &env).unwrap(),
            ExecOutcome::PasteText(text) if text == item.title));
        provider.query(&ctx);
        assert!(provider.execute(&item.id, "copy", &env).is_err());
    }
}
