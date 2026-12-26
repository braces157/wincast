//! Cron, chmod, CIDR, colors and Unicode.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{PCSTR, s, w};

use super::datetime::{self, DAY};
use super::provider::starts_with_ci;
use super::{Ask, Row};
use crate::providers::utilities::parse_color;

// ---- Cron ----

const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAY_NAMES: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const CRON_RUNS: usize = 5;
/// Eight years, so 29 February is found across a century that skips it.
const CRON_HORIZON_DAYS: i64 = 366 * 8;

/// The allowed values of one cron field, one bit each.
struct Field {
    bits: u64,
    any: bool,
    step: Option<u32>,
}

impl Field {
    fn has(&self, value: i64) -> bool {
        self.bits >> value & 1 == 1
    }

    fn values(&self) -> Vec<i64> {
        (0..64).filter(|value| self.has(*value)).collect()
    }

    fn single(&self) -> Option<i64> {
        (self.bits.count_ones() == 1).then(|| i64::from(self.bits.trailing_zeros()))
    }
}

struct Cron {
    minute: Field,
    hour: Field,
    day: Field,
    month: Field,
    weekday: Field,
}

fn parse_cron_value(text: &str, names: &[&str], first: u32) -> Option<u32> {
    text.parse().ok().or_else(|| {
        (text.len() == 3)
            .then(|| names.iter().position(|name| starts_with_ci(name, text)))
            .flatten()
            .map(|index| index as u32 + first)
    })
}

fn parse_field(text: &str, low: u32, high: u32, names: &[&str]) -> Option<Field> {
    let mut bits = 0u64;
    let mut only_step = None;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, step.parse::<u32>().ok().filter(|step| *step > 0)?),
            None => (part, 1),
        };
        let (from, to) = if range == "*" {
            (low, high)
        } else if let Some((from, to)) = range.split_once('-') {
            (
                parse_cron_value(from, names, low)?,
                parse_cron_value(to, names, low)?,
            )
        } else {
            let value = parse_cron_value(range, names, low)?;
            // `5/15` means from 5 to the end in steps of 15.
            (value, if part.contains('/') { high } else { value })
        };
        if from < low || to > high || from > to {
            return None;
        }
        (from..=to)
            .step_by(step as usize)
            .for_each(|value| bits |= 1 << value);
        if range == "*" && step > 1 && text == part {
            only_step = Some(step);
        }
    }
    Some(Field {
        bits,
        any: text == "*",
        step: only_step,
    })
}

fn parse_cron(text: &str) -> Option<Cron> {
    let text = match text.trim() {
        "@hourly" => "0 * * * *",
        "@daily" | "@midnight" => "0 0 * * *",
        "@weekly" => "0 0 * * 0",
        "@monthly" => "0 0 1 * *",
        "@yearly" | "@annually" => "0 0 1 1 *",
        other => other,
    };
    let [minute, hour, day, month, weekday] = text.split_whitespace().collect::<Vec<_>>()[..]
        .try_into()
        .ok()?;
    let mut weekday = parse_field(weekday, 0, 7, &DAY_NAMES)?;
    // Cron accepts both 0 and 7 for Sunday.
    weekday.bits = (weekday.bits | weekday.bits >> 7) & 0x7f;
    Some(Cron {
        minute: parse_field(minute, 0, 59, &[])?,
        hour: parse_field(hour, 0, 23, &[])?,
        day: parse_field(day, 1, 31, &[])?,
        month: parse_field(month, 1, 12, &MONTH_NAMES)?,
        weekday,
    })
}

/// `1, 2, 3, 5` as `1 to 3 and 5`.
fn describe_values(values: &[i64], name: impl Fn(i64) -> String) -> String {
    let mut parts = Vec::new();
    let mut index = 0;
    while index < values.len() {
        let start = index;
        while index + 1 < values.len() && values[index + 1] == values[index] + 1 {
            index += 1;
        }
        if index - start >= 2 {
            parts.push(format!(
                "{} to {}",
                name(values[start]),
                name(values[index])
            ));
        } else {
            parts.extend(values[start..=index].iter().map(|value| name(*value)));
        }
        index += 1;
    }
    match parts.pop() {
        Some(last) if !parts.is_empty() => format!("{} and {last}", parts.join(", ")),
        Some(only) => only,
        None => String::new(),
    }
}

impl Cron {
    fn describe(&self) -> String {
        let plain = |value: i64| value.to_string();
        let mut text = match (self.minute.single(), self.hour.single()) {
            (Some(minute), Some(hour)) => format!("At {hour:02}:{minute:02}"),
            (Some(minute), None) if self.hour.bits.count_ones() <= 4 => {
                let times = self.hour.values();
                format!(
                    "At {}",
                    describe_each(&times, |hour| format!("{hour:02}:{minute:02}"))
                )
            }
            _ => {
                let minutes = if self.minute.any {
                    "Every minute".to_owned()
                } else if let Some(step) = self.minute.step {
                    format!("Every {step} minutes")
                } else if self.minute.single() == Some(0) {
                    "On the hour".to_owned()
                } else {
                    format!(
                        "At minute {}",
                        describe_values(&self.minute.values(), plain)
                    )
                };
                let hours = if self.hour.any {
                    String::new()
                } else if let Some(step) = self.hour.step {
                    format!(", every {step} hours")
                } else {
                    format!(", in hour {}", describe_values(&self.hour.values(), plain))
                };
                format!("{minutes}{hours}")
            }
        };
        let day = (!self.day.any).then(|| {
            format!(
                "on day {} of the month",
                describe_values(&self.day.values(), plain)
            )
        });
        let weekday = (!self.weekday.any).then(|| {
            let name = |value: i64| DAY_NAMES[value as usize].to_owned();
            format!("on {}", describe_values(&self.weekday.values(), name))
        });
        match (day, weekday) {
            // When both are limited, cron runs on days that match either one.
            (Some(day), Some(weekday)) => text.push_str(&format!(", {day} or {weekday}")),
            (Some(only), None) | (None, Some(only)) => text.push_str(&format!(", {only}")),
            (None, None) if self.hour.bits.count_ones() <= 4 => text.push_str(", every day"),
            (None, None) => {}
        }
        if !self.month.any {
            let name = |value: i64| MONTH_NAMES[(value - 1) as usize].to_owned();
            text.push_str(&format!(
                ", in {}",
                describe_values(&self.month.values(), name)
            ));
        }
        text
    }

    fn runs_on(&self, days: i64) -> bool {
        let (_, month, day) = crate::core::civil_from_days(days);
        let weekday = self.weekday.has((days + 4).rem_euclid(7));
        let day = self.day.has(day);
        self.month.has(month)
            && if self.day.any || self.weekday.any {
                day && weekday
            } else {
                day || weekday
            }
    }

    /// The next local times after `now`, in local seconds.
    fn next_runs(&self, now: i64) -> Vec<i64> {
        let today = now.div_euclid(DAY);
        let (hours, minutes) = (self.hour.values(), self.minute.values());
        (today..today + CRON_HORIZON_DAYS)
            .filter(|day| self.runs_on(*day))
            .flat_map(|day| {
                hours.iter().flat_map({
                    let minutes = &minutes;
                    move |hour| {
                        minutes
                            .iter()
                            .map(move |minute| day * DAY + hour * 3600 + minute * 60)
                    }
                })
            })
            .filter(|time| *time > now)
            .take(CRON_RUNS)
            .collect()
    }
}

fn describe_each(values: &[i64], name: impl Fn(i64) -> String) -> String {
    let mut parts: Vec<String> = values.iter().map(|value| name(*value)).collect();
    match parts.pop() {
        Some(last) if !parts.is_empty() => format!("{} and {last}", parts.join(", ")),
        Some(only) => only,
        None => String::new(),
    }
}

pub(super) fn cron_rows(ask: &Ask, out: &mut Vec<Row>) {
    if ask.text.is_empty() {
        for (expression, note) in [
            ("*/5 * * * *", "Every 5 minutes"),
            ("0 9 * * 1-5", "Weekdays at 09:00"),
            ("0 0 * * *", "Every midnight"),
            ("0 0 1 * *", "First day of each month"),
            ("30 4 * * 0", "Sundays at 04:30"),
        ] {
            out.push(Row::copy(expression, note, expression));
        }
        return;
    }
    let Some(cron) = parse_cron(ask.text) else {
        out.push(Row::hint(
            "Five fields: minute hour day month weekday",
            "Example: 0 9 * * 1-5 runs on weekdays at 09:00",
            "cron 0 9 * * 1-5",
        ));
        return;
    };
    let now = datetime::to_local(crate::core::now_epoch_secs(), None);
    let runs = cron.next_runs(now);
    let when = |time: i64| {
        format!(
            "{} {}",
            datetime::long_date(time.div_euclid(DAY)),
            datetime::clock(time)
        )
    };
    let list: Vec<String> = runs.iter().map(|time| when(*time)).collect();
    let next = list.first().cloned().unwrap_or_else(|| "Never runs".into());
    out.push(
        Row::value(cron.describe(), format!("Next: {next}"))
            .meta("Schedule", ask.text)
            .meta("Next run", &next),
    );
    if !list.is_empty() {
        let text = list.join("\n");
        out.push(
            Row::copy("Next Runs", format!("{} in local time", list.len()), &text).code(&text),
        );
    }
}

// ---- chmod ----

fn mode_from_symbols(text: &str) -> Option<u32> {
    let symbols = if text.len() == 10 {
        text.get(1..)?
    } else {
        text
    };
    if symbols.len() != 9 {
        return None;
    }
    symbols
        .bytes()
        .enumerate()
        .try_fold(0, |mode, (index, byte)| {
            let bit = 1 << (8 - index);
            match byte {
                b'-' => Some(mode),
                _ if byte == b"rwx"[index % 3] => Some(mode | bit),
                _ => None,
            }
        })
}

fn mode_symbols(mode: u32) -> String {
    (0..9)
        .map(|index| {
            if mode >> (8 - index) & 1 == 1 {
                char::from(b"rwx"[index % 3])
            } else {
                '-'
            }
        })
        .collect()
}

pub(super) fn chmod_rows(ask: &Ask, out: &mut Vec<Row>) {
    if ask.text.is_empty() {
        for (mode, note) in [
            ("755", "Programs and folders everyone may use"),
            ("644", "Files everyone may read"),
            ("600", "Private files, such as SSH keys"),
            ("700", "Private folders and scripts"),
            ("775", "Folders shared with a group"),
        ] {
            out.push(Row::copy(
                format!("{mode}  {}", mode_symbols(octal(mode))),
                note,
                mode,
            ));
        }
        return;
    }
    let mode = if ask.text.len() <= 4 && ask.text.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        octal(ask.text)
    } else if let Some(mode) = mode_from_symbols(ask.text) {
        mode
    } else {
        return;
    };
    let who = |shift: u32| {
        let names = [(4, "read"), (2, "write"), (1, "execute")];
        let allowed: Vec<&str> = names
            .into_iter()
            .filter(|(bit, _)| mode >> shift & bit != 0)
            .map(|(_, name)| name)
            .collect();
        if allowed.is_empty() {
            "nothing".to_owned()
        } else {
            allowed.join(", ")
        }
    };
    let special: Vec<&str> = [(0o4000, "setuid"), (0o2000, "setgid"), (0o1000, "sticky")]
        .into_iter()
        .filter(|(bit, _)| mode & bit != 0)
        .map(|(_, name)| name)
        .collect();
    let mut row = Row::value(mode_symbols(mode), format!("Owner can {}", who(6)))
        .meta("Octal", format!("{mode:03o}"))
        .meta("Owner", who(6))
        .meta("Group", who(3))
        .meta("Others", who(0));
    if !special.is_empty() {
        row = row.meta("Special", special.join(", "));
    }
    out.push(row);
    out.push(Row::value(format!("{mode:03o}"), "Octal"));
    out.push(Row::value(format!("chmod {mode:03o} "), "Command"));
}

fn octal(text: &str) -> u32 {
    u32::from_str_radix(text, 8).unwrap_or(0)
}

// ---- CIDR ----

pub(super) fn cidr_rows(ask: &Ask, out: &mut Vec<Row>) {
    let (address, prefix) = ask.text.split_once('/').unwrap_or((ask.text, ""));
    let Ok(address) = address.trim().parse::<IpAddr>() else {
        return;
    };
    match address {
        IpAddr::V4(address) => push_v4(address, prefix.trim(), out),
        IpAddr::V6(address) => push_v6(address, prefix.trim(), out),
    }
}

fn push_v4(address: Ipv4Addr, prefix: &str, out: &mut Vec<Row>) {
    let bits = if prefix.is_empty() {
        Some(32)
    } else if let Ok(mask) = prefix.parse::<Ipv4Addr>() {
        let mask = u32::from(mask);
        (mask.leading_ones() + mask.trailing_zeros() == 32 || mask == 0)
            .then(|| mask.leading_ones())
    } else {
        prefix.parse().ok().filter(|bits| *bits <= 32)
    };
    let Some(bits) = bits else {
        return;
    };
    let mask = u32::MAX.checked_shl(32 - bits).unwrap_or(0);
    let first = u32::from(address) & mask;
    let last = first | !mask;
    let hosts = if bits >= 31 {
        1u64 << (32 - bits)
    } else {
        (1u64 << (32 - bits)) - 2
    };
    let (low, high) = if bits >= 31 {
        (first, last)
    } else {
        (first + 1, last - 1)
    };
    let ip = |value: u32| Ipv4Addr::from(value).to_string();
    let kind = if address.is_loopback() {
        "Loopback"
    } else if address.is_private() {
        "Private"
    } else if address.is_link_local() {
        "Link-local"
    } else if address.is_multicast() {
        "Multicast"
    } else {
        "Public"
    };
    let range = format!("{} - {}", ip(low), ip(high));
    out.push(
        Row::value(&range, format!("{hosts} usable addresses"))
            .meta("Network", format!("{}/{bits}", ip(first)))
            .meta("Netmask", ip(mask))
            .meta("Wildcard", ip(!mask))
            .meta("Broadcast", ip(last))
            .meta("Hosts", hosts.to_string())
            .meta("Type", kind),
    );
    out.push(Row::value(format!("{}/{bits}", ip(first)), "Network"));
    out.push(Row::value(ip(mask), "Netmask"));
    out.push(Row::value(ip(last), "Broadcast"));
    out.push(Row::value(ip(!mask), "Wildcard mask"));
    out.push(Row::value(
        u32::from(address).to_string(),
        "Address as a number",
    ));
}

fn push_v6(address: Ipv6Addr, prefix: &str, out: &mut Vec<Row>) {
    let bits = if prefix.is_empty() {
        Some(128)
    } else {
        prefix.parse().ok()
    };
    let Some(bits) = bits.filter(|bits: &u32| *bits <= 128) else {
        return;
    };
    let mask = u128::MAX.checked_shl(128 - bits).unwrap_or(0);
    let first = u128::from(address) & mask;
    let last = first | !mask;
    let ip = |value: u128| Ipv6Addr::from(value).to_string();
    let count = match 128 - bits {
        free @ 0..=63 => (1u64 << free).to_string(),
        free => format!("2^{free}"),
    };
    out.push(
        Row::value(
            format!("{}/{bits}", ip(first)),
            format!("{count} addresses"),
        )
        .meta("First", ip(first))
        .meta("Last", ip(last)),
    );
    out.push(Row::value(ip(first), "First address"));
    out.push(Row::value(ip(last), "Last address"));
    let full: Vec<String> = address
        .segments()
        .iter()
        .map(|segment| format!("{segment:04x}"))
        .collect();
    out.push(Row::value(full.join(":"), "Written in full"));
}

// ---- Colors ----

const COLORS: &str = include_str!("data/colors.tsv");

fn named_colors() -> impl Iterator<Item = (&'static str, (u8, u8, u8))> {
    COLORS.lines().filter_map(|line| {
        let (name, hex) = line.split_once('\t')?;
        let value = u32::from_str_radix(hex, 16).ok()?;
        Some((name, ((value >> 16) as u8, (value >> 8) as u8, value as u8)))
    })
}

fn read_color(text: &str) -> Option<(u8, u8, u8)> {
    let text = text.trim();
    named_colors()
        .find(|(name, _)| name.eq_ignore_ascii_case(text))
        .map(|(_, rgb)| rgb)
        .or_else(|| parse_color(text))
        .or_else(|| {
            let bare = matches!(text.len(), 3 | 6) && text.bytes().all(|b| b.is_ascii_hexdigit());
            bare.then(|| parse_color(&format!("#{text}"))).flatten()
        })
}

fn hex((r, g, b): (u8, u8, u8)) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

fn mix(from: (u8, u8, u8), to: u8, amount: f64) -> (u8, u8, u8) {
    let blend = |channel: u8| {
        (f64::from(channel) + (f64::from(to) - f64::from(channel)) * amount).round() as u8
    };
    (blend(from.0), blend(from.1), blend(from.2))
}

/// Turns the color wheel by `degrees`, keeping lightness and strength.
fn turn_hue((r, g, b): (u8, u8, u8), degrees: f64) -> (u8, u8, u8) {
    let [r, g, b] = [r, g, b].map(|channel| f64::from(channel) / 255.0);
    let (high, low) = (r.max(g).max(b), r.min(g).min(b));
    let (light, spread) = ((high + low) / 2.0, high - low);
    if spread == 0.0 {
        let gray = (light * 255.0).round() as u8;
        return (gray, gray, gray);
    }
    let hue = if high == r {
        (g - b) / spread
    } else if high == g {
        (b - r) / spread + 2.0
    } else {
        (r - g) / spread + 4.0
    };
    let hue = (hue * 60.0 + degrees).rem_euclid(360.0) / 60.0;
    let second = spread * (1.0 - (hue % 2.0 - 1.0).abs());
    let (r, g, b) = match hue as u32 {
        0 => (spread, second, 0.0),
        1 => (second, spread, 0.0),
        2 => (0.0, spread, second),
        3 => (0.0, second, spread),
        4 => (second, 0.0, spread),
        _ => (spread, 0.0, second),
    };
    let base = light - spread / 2.0;
    let byte = |channel: f64| ((channel + base) * 255.0).round() as u8;
    (byte(r), byte(g), byte(b))
}

fn swatch(rgb: (u8, u8, u8), label: impl Into<String>) -> Row {
    Row::value(hex(rgb), label).badge("Color")
}

pub(super) fn color_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(base) = read_color(ask.text) else {
        let wanted = ask.text.replace(' ', "").to_ascii_lowercase();
        out.extend(
            named_colors()
                .filter(|(name, _)| name.contains(&wanted))
                .map(|(name, rgb)| swatch(rgb, name)),
        );
        return;
    };
    let nearest = named_colors().min_by_key(|(_, rgb)| {
        let gap = |a: u8, b: u8| i64::from(a.abs_diff(b)).pow(2);
        gap(rgb.0, base.0) + gap(rgb.1, base.1) + gap(rgb.2, base.2)
    });
    let label = match nearest {
        Some((name, rgb)) if rgb == base => name.to_owned(),
        Some((name, _)) => format!("Closest name: {name}"),
        None => String::new(),
    };
    out.push(swatch(base, label));
    for percent in [20, 40, 60, 80] {
        out.push(swatch(
            mix(base, 255, f64::from(percent) / 100.0),
            format!("{percent}% lighter"),
        ));
    }
    for percent in [20, 40, 60, 80] {
        out.push(swatch(
            mix(base, 0, f64::from(percent) / 100.0),
            format!("{percent}% darker"),
        ));
    }
    for (degrees, label) in [
        (180.0, "Complement"),
        (120.0, "Triad, first"),
        (240.0, "Triad, second"),
        (30.0, "Neighbor, warmer or cooler"),
        (330.0, "Neighbor on the other side"),
    ] {
        out.push(swatch(turn_hue(base, degrees), label));
    }
}

/// WCAG relative luminance.
fn luminance((r, g, b): (u8, u8, u8)) -> f64 {
    let linear = |channel: u8| {
        let value = f64::from(channel) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `contrast #777 white`; the second color defaults to both white and black.
pub(super) fn contrast_rows(ask: &Ask, out: &mut Vec<Row>) {
    let text = ask.text.replace(" on ", " ").replace(" vs ", " ");
    let colors: Vec<(u8, u8, u8)> = text.split_whitespace().filter_map(read_color).collect();
    let pairs = match colors[..] {
        [] => return,
        [only] => vec![(only, (255, 255, 255)), (only, (0, 0, 0))],
        [first, second, ..] => vec![(first, second)],
    };
    for (first, second) in pairs {
        let ratio = contrast(first, second);
        // Rounding up could claim a pass that the exact ratio does not reach.
        let shown = (ratio * 100.0).floor() / 100.0;
        let verdict = match ratio {
            7.0.. => "Passes AAA for all text",
            4.5.. => "Passes AA for all text",
            3.0.. => "Passes AA for large text and icons only",
            _ => "Too low for text",
        };
        let mark = |limit: f64| if ratio >= limit { "Pass" } else { "Fail" };
        out.push(
            Row::value(
                format!("{shown:.2}:1"),
                format!("{verdict} · {} on {}", hex(first), hex(second)),
            )
            .meta("Text, AA", mark(4.5))
            .meta("Text, AAA", mark(7.0))
            .meta("Large, AA", mark(3.0))
            .meta("Large, AAA", mark(4.5)),
        );
    }
}

// ---- Unicode ----

/// Character names from the copy of ICU that ships with Windows. It is loaded only while a
/// Unicode query runs, so Wincast carries no name table.
struct Names {
    library: HMODULE,
    char_name: CharName,
}

type CharName = unsafe extern "C" fn(u32, i32, *mut u8, i32, *mut i32) -> i32;

impl Names {
    fn load() -> Option<Self> {
        // SAFETY: The name is a constant, and the search is limited to System32.
        let library = unsafe { LoadLibraryExW(w!("icu.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) };
        let library = library.ok()?;
        // SAFETY: `library` is a live module.
        let address = unsafe { GetProcAddress(library, PCSTR(s!("u_charName").0)) };
        let Some(address) = address else {
            // SAFETY: The module was loaded above and is not used again.
            let _ = unsafe { FreeLibrary(library) };
            return None;
        };
        Some(Self {
            library,
            // SAFETY: ICU documents this signature for `u_charName`.
            char_name: unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, CharName>(address)
            },
        })
    }

    fn get(&self, character: char) -> Option<String> {
        const EXTENDED_NAME: i32 = 2;
        let mut buffer = [0u8; 128];
        let mut status = 0;
        // SAFETY: The pointers are valid and ICU writes at most the length it is given.
        let length = unsafe {
            (self.char_name)(
                character as u32,
                EXTENDED_NAME,
                buffer.as_mut_ptr(),
                buffer.len() as i32,
                &mut status,
            )
        };
        let name = buffer.get(..usize::try_from(length).ok()?)?;
        (status <= 0 && !name.is_empty()).then(|| String::from_utf8_lossy(name).into_owned())
    }
}

impl Drop for Names {
    fn drop(&mut self) {
        // SAFETY: The module was loaded by `load` and the function pointer dies with `self`.
        let _ = unsafe { FreeLibrary(self.library) };
    }
}

fn parse_code_point(text: &str) -> Option<char> {
    let digits = ["U+", "u+", "\\u", "0x"]
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix))?;
    let digits = digits.trim_matches(['{', '}']);
    char::from_u32(u32::from_str_radix(digits, 16).ok()?)
}

fn push_character(character: char, names: Option<&Names>, out: &mut Vec<Row>) {
    let name = names
        .and_then(|names| names.get(character))
        .unwrap_or_else(|| "Unnamed character".into());
    let mut buffer = [0u8; 4];
    let bytes: Vec<String> = character
        .encode_utf8(&mut buffer)
        .bytes()
        .map(|byte| format!("{byte:02X}"))
        .collect();
    let code = character as u32;
    let units: Vec<String> = character
        .encode_utf16(&mut [0; 2])
        .iter()
        .map(|unit| format!("\\u{unit:04X}"))
        .collect();
    let shown = if character.is_control() || character.is_whitespace() {
        String::new()
    } else {
        format!("{character}  ")
    };
    out.push(
        Row::copy(format!("{shown}{name}"), format!("U+{code:04X}"), character)
            .meta("Code point", format!("U+{code:04X}"))
            .meta("UTF-8", bytes.join(" "))
            .meta("HTML", format!("&#x{code:X};"))
            .meta("JavaScript", units.concat())
            .meta("CSS", format!("\\{code:X}"))
            .meta("Alt code", format!("Alt+{code}")),
    );
}

/// Characters by code point, by name, or the ones in typed or copied text.
pub(super) fn unicode_rows(ask: &Ask, out: &mut Vec<Row>) {
    const MAX_ROWS: usize = 40;
    const MIN_NAME: usize = 3;
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let names = Names::load();
    let codes: Vec<char> = text
        .split_whitespace()
        .filter_map(parse_code_point)
        .collect();
    if !codes.is_empty() {
        for character in codes.into_iter().take(MAX_ROWS) {
            push_character(character, names.as_ref(), out);
        }
        return;
    }
    let searches_names = !ask.uses_clipboard()
        && text.len() >= MIN_NAME
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-'));
    if searches_names && let Some(names) = &names {
        let wanted = text.to_ascii_uppercase();
        let words: Vec<&str> = wanted.split_whitespace().collect();
        // The first plane holds the scripts and symbols; the emoji block follows further up.
        let found = ('\u{20}'..='\u{33ff}')
            .chain('\u{1f000}'..='\u{1faff}')
            .filter(|c| !ask.ctx.is_cancelled() && !c.is_control())
            .filter(|c| {
                names.get(*c).is_some_and(|name| {
                    words
                        .iter()
                        .all(|word| name.split([' ', '-']).any(|part| part.starts_with(word)))
                })
            })
            .take(MAX_ROWS);
        for character in found {
            push_character(character, Some(names), out);
        }
        return;
    }
    let mut seen = Vec::new();
    for character in text.chars() {
        if !seen.contains(&character) {
            seen.push(character);
            push_character(character, names.as_ref(), out);
        }
        if seen.len() == MAX_ROWS {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_is_described_in_words() {
        for (text, expected) in [
            ("*/5 * * * *", "Every 5 minutes"),
            ("0 9 * * 1-5", "At 09:00, on Monday to Friday"),
            ("0 0 1 * *", "At 00:00, on day 1 of the month"),
            ("30 4 * * 0", "At 04:30, on Sunday"),
            ("30 4 * * 7", "At 04:30, on Sunday"),
            ("0 0 * * *", "At 00:00, every day"),
            ("@hourly", "On the hour"),
            ("0 */6 * * *", "At 00:00, 06:00, 12:00 and 18:00, every day"),
            (
                "0 0 1,15 * mon",
                "At 00:00, on day 1 and 15 of the month or on Monday",
            ),
            (
                "15 14 1 jan-mar *",
                "At 14:15, on day 1 of the month, in January to March",
            ),
        ] {
            assert_eq!(parse_cron(text).expect(text).describe(), expected, "{text}");
        }
        for bad in [
            "",
            "* * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "*/0 * * * *",
            "5-1 * * * *",
            "a b c d e",
        ] {
            assert!(parse_cron(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn cron_finds_the_next_runs() {
        let start = datetime::days_from_civil(2026, 12, 25) * DAY + 9 * 3600;
        let next = |text: &str| -> Vec<String> {
            parse_cron(text)
                .unwrap()
                .next_runs(start)
                .into_iter()
                .map(|time| {
                    format!(
                        "{} {}",
                        datetime::iso_date(time.div_euclid(DAY)),
                        datetime::clock(time)
                    )
                })
                .collect()
        };
        assert_eq!(
            next("0 9 * * 1-5")[..2],
            ["2026-12-28 09:00", "2026-12-29 09:00"]
        );
        assert_eq!(
            next("*/20 * * * *")[..2],
            ["2026-12-25 09:20", "2026-12-25 09:40"]
        );
        assert_eq!(
            next("0 0 29 2 *")[..2],
            ["2028-02-29 00:00", "2032-02-29 00:00"]
        );
        assert!(next("0 0 31 2 *").is_empty());
    }

    #[test]
    fn modes_convert_both_ways() {
        assert_eq!(mode_symbols(0o755), "rwxr-xr-x");
        assert_eq!(mode_from_symbols("rw-r--r--"), Some(0o644));
        assert_eq!(mode_from_symbols("drwxr-xr-x"), Some(0o755));
        assert_eq!(mode_from_symbols("rwxrwxrwz"), None);
        assert_eq!(mode_from_symbols("wrxr-xr-x"), None);
    }

    fn first(rows: fn(&str, &mut Vec<Row>), text: &str) -> String {
        let mut out = Vec::new();
        rows(text, &mut out);
        out.remove(0).into_payload()
    }

    #[test]
    fn subnets_have_the_right_edges() {
        let range = |text: &str, out: &mut Vec<Row>| {
            let (address, prefix) = text.split_once('/').unwrap();
            push_v4(address.parse().unwrap(), prefix, out);
        };
        assert_eq!(
            first(range, "192.168.1.77/24"),
            "192.168.1.1 - 192.168.1.254"
        );
        assert_eq!(
            first(range, "10.0.0.0/255.0.0.0"),
            "10.0.0.1 - 10.255.255.254"
        );
        assert_eq!(first(range, "10.0.0.4/31"), "10.0.0.4 - 10.0.0.5");
        assert_eq!(first(range, "1.2.3.4/32"), "1.2.3.4 - 1.2.3.4");
        assert_eq!(first(range, "8.8.8.8/0"), "0.0.0.1 - 255.255.255.254");
        let mut out = Vec::new();
        push_v4(Ipv4Addr::LOCALHOST, "33", &mut out);
        push_v4(Ipv4Addr::LOCALHOST, "255.0.255.0", &mut out);
        push_v6(Ipv6Addr::LOCALHOST, "129", &mut out);
        assert!(out.is_empty());
        push_v6("2001:db8::1".parse().unwrap(), "32", &mut out);
        assert_eq!(out.remove(0).into_payload(), "2001:db8::/32");
    }

    #[test]
    fn contrast_matches_wcag_examples() {
        let ratio = |a, b| contrast(read_color(a).unwrap(), read_color(b).unwrap());
        assert!((ratio("black", "white") - 21.0).abs() < 1e-9);
        assert!((ratio("#777", "#fff") - 4.478).abs() < 0.001);
        assert!((ratio("777777", "white") - 4.478).abs() < 0.001);
        assert_eq!(ratio("red", "#FF0000"), 1.0);
    }

    #[test]
    fn hue_turns_keep_grays_and_complement_primaries() {
        assert_eq!(turn_hue((255, 0, 0), 180.0), (0, 255, 255));
        assert_eq!(turn_hue((255, 0, 0), 120.0), (0, 255, 0));
        assert_eq!(turn_hue((90, 90, 90), 120.0), (90, 90, 90));
        assert_eq!(turn_hue((12, 200, 99), 360.0), (12, 200, 99));
        assert_eq!(named_colors().count(), 148);
    }

    #[test]
    fn windows_supplies_character_names() {
        let names = Names::load().expect("icu.dll ships with Windows 10 1903 and later");
        assert_eq!(
            names.get('é').as_deref(),
            Some("LATIN SMALL LETTER E WITH ACUTE")
        );
        assert_eq!(names.get('→').as_deref(), Some("RIGHTWARDS ARROW"));
        assert_eq!(parse_code_point("U+2192"), Some('→'));
        assert_eq!(parse_code_point("\\u{1F600}"), Some('😀'));
        assert_eq!(parse_code_point("U+D800"), None);
        assert_eq!(parse_code_point("2192"), None);
    }
}
