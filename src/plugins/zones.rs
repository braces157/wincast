//! World clock. Offsets and daylight saving come from the Windows time zone database.

use std::sync::OnceLock;

use windows::Win32::System::Time::{DYNAMIC_TIME_ZONE_INFORMATION, EnumDynamicTimeZoneInformation};

use super::datetime::{DAY, clock, to_local, to_utc, weekday};
use super::provider::starts_with_ci;
use super::{Ask, Row};
use crate::core::now_epoch_secs;

/// City or abbreviation, then the Windows zone id.
const PLACES: &str = include_str!("data/zones.tsv");
const FAVORITES: [&str; 10] = [
    "UTC",
    "Los Angeles",
    "New York",
    "London",
    "Paris",
    "Dubai",
    "Mumbai",
    "Singapore",
    "Tokyo",
    "Sydney",
];
const MAX_ZONES: u32 = 1_000;

type Zone = DYNAMIC_TIME_ZONE_INFORMATION;

fn places() -> impl Iterator<Item = (&'static str, &'static str)> {
    PLACES.lines().filter_map(|line| line.split_once('\t'))
}

fn zone_key(zone: &Zone) -> String {
    let key = &zone.TimeZoneKeyName;
    let end = key.iter().position(|unit| *unit == 0).unwrap_or(key.len());
    String::from_utf16_lossy(&key[..end])
}

/// Loads one zone. Windows reads these from the registry, so the last few are remembered.
fn zone(id: &str) -> Option<Zone> {
    static ZONES: OnceLock<Vec<(String, Zone)>> = OnceLock::new();
    ZONES
        .get_or_init(|| {
            let wanted: std::collections::HashSet<&str> = places().map(|(_, id)| id).collect();
            (0..MAX_ZONES)
                .map_while(|index| {
                    let mut zone = Zone::default();
                    // SAFETY: `zone` is a valid out pointer. A nonzero result ends the list.
                    let status = unsafe { EnumDynamicTimeZoneInformation(index, &mut zone) };
                    (status == 0).then_some(zone)
                })
                .map(|zone| (zone_key(&zone), zone))
                .filter(|(key, _)| wanted.contains(key.as_str()))
                .collect()
        })
        .iter()
        .find(|(key, _)| key == id)
        .map(|(_, zone)| *zone)
}

fn find_place(text: &str) -> Option<(&'static str, &'static str)> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    places()
        .find(|(name, _)| name.eq_ignore_ascii_case(text))
        .or_else(|| {
            (text.len() >= 3)
                .then(|| places().find(|(name, _)| starts_with_ci(name, text)))
                .flatten()
        })
}

/// `5pm`, `5:30 pm`, `17:00`, `noon` as seconds after midnight.
pub(super) fn parse_clock(text: &str) -> Option<i64> {
    let text = text.trim().to_ascii_lowercase();
    match text.as_str() {
        "noon" => return Some(12 * 3600),
        "midnight" => return Some(0),
        _ => {}
    }
    let (digits, half) = if let Some(rest) = text.strip_suffix("am") {
        (rest, Some(0))
    } else if let Some(rest) = text.strip_suffix("pm") {
        (rest, Some(12))
    } else {
        (text.as_str(), None)
    };
    let mut parts = digits.trim().split(':');
    let mut hour: i64 = parts.next()?.parse().ok()?;
    let minute: i64 = parts.next().map_or(Some(0), |part| part.parse().ok())?;
    let second: i64 = parts.next().map_or(Some(0), |part| part.parse().ok())?;
    if parts.next().is_some() || !(0..60).contains(&minute) || !(0..60).contains(&second) {
        return None;
    }
    match half {
        Some(offset) if (1..=12).contains(&hour) => hour = hour % 12 + offset,
        Some(_) => return None,
        None if !(0..24).contains(&hour) => return None,
        None => {}
    }
    Some(hour * 3600 + minute * 60 + second)
}

fn offset_text(seconds: i64) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let minutes = seconds.abs() / 60;
    format!("UTC{sign}{}:{:02}", minutes / 60, minutes % 60)
}

fn gap_text(seconds: i64) -> String {
    if seconds == 0 {
        return "same time as here".into();
    }
    let hours = super::convert::trim(seconds.abs() as f64 / 3600.0);
    let plural = if hours == "1" { "" } else { "s" };
    let side = if seconds > 0 { "ahead" } else { "behind" };
    format!("{hours} hour{plural} {side}")
}

fn push_place(name: &str, id: &str, utc: i64, out: &mut Vec<Row>) {
    let Some(zone) = zone(id) else {
        return;
    };
    let there = to_local(utc, Some(&zone));
    let here = to_local(utc, None);
    let day = match there.div_euclid(DAY) - here.div_euclid(DAY) {
        1 => "tomorrow, ",
        -1 => "yesterday, ",
        _ => "",
    };
    let time = clock(there);
    out.push(
        Row::copy(
            format!("{time}  {name}"),
            format!(
                "{day}{} · {}",
                weekday(there.div_euclid(DAY)),
                gap_text(there - here)
            ),
            &time,
        )
        .meta("Date", super::datetime::iso_date(there.div_euclid(DAY)))
        .meta("Offset", offset_text(there - utc))
        .meta("Difference", gap_text(there - here))
        .meta("Zone", id),
    );
}

pub(super) fn rows(ask: &Ask, out: &mut Vec<Row>) {
    let now = now_epoch_secs();
    let text = ask.text.strip_prefix("in ").unwrap_or(ask.text);
    if text.is_empty() {
        let local = to_local(now, None);
        out.push(Row::copy(
            format!("{}  Here", clock(local)),
            format!(
                "{} · {}",
                weekday(local.div_euclid(DAY)),
                offset_text(local - now)
            ),
            clock(local),
        ));
        for name in FAVORITES {
            if let Some((name, id)) = find_place(name) {
                push_place(name, id, now, out);
            }
        }
        return;
    }
    if convert(text, now, out) {
        return;
    }
    for (name, id) in places()
        .filter(|(name, _)| starts_with_ci(name, text))
        .take(12)
    {
        push_place(name, id, now, out);
    }
}

/// Recognizes `5pm london in tokyo` and `time in paris`.
pub(super) fn root(ask: &Ask, out: &mut Vec<Row>) {
    let text = ask.text;
    if text.starts_with(|c: char| c.is_ascii_digit()) && text.contains(' ') {
        convert(text, now_epoch_secs(), out);
    }
}

/// `<time> <place> in <place>`; the second place defaults to here.
fn convert(text: &str, now: i64, out: &mut Vec<Row>) -> bool {
    let lower = text.to_ascii_lowercase();
    let (from, to) = [" in ", " to "]
        .iter()
        .find_map(|middle| lower.split_once(middle))
        .map_or((lower.as_str(), None), |(from, to)| (from, Some(to)));
    // The clock is the longest leading run of words that reads as a time.
    let cut = from
        .match_indices(' ')
        .map(|(index, _)| index)
        .rev()
        .find(|index| parse_clock(&from[..*index]).is_some());
    let Some(cut) = cut else {
        return false;
    };
    let (Some(time), Some((from_name, from_id))) =
        (parse_clock(&from[..cut]), find_place(&from[cut..]))
    else {
        return false;
    };
    let Some(source) = zone(from_id) else {
        return false;
    };
    let date = to_local(now, Some(&source)).div_euclid(DAY);
    let instant = to_utc(date * DAY + time, Some(&source));
    match to.map(str::trim) {
        None | Some("here" | "local" | "my time") => {
            let here = to_local(instant, None);
            out.push(Row::copy(
                format!("{}  Here", clock(here)),
                format!(
                    "{} · when it is {} in {from_name}",
                    weekday(here.div_euclid(DAY)),
                    clock(time)
                ),
                clock(here),
            ));
        }
        Some(place) => {
            let Some((name, id)) = find_place(place) else {
                return false;
            };
            push_place(name, id, instant, out);
        }
    }
    push_place(from_name, from_id, instant, out);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_place_uses_a_zone_windows_knows() {
        let missing: Vec<_> = places().filter(|(_, id)| zone(id).is_none()).collect();
        assert!(missing.is_empty(), "{missing:?}");
        assert!(places().count() > 150);
        for name in FAVORITES {
            assert!(find_place(name).is_some(), "{name}");
        }
    }

    #[test]
    fn known_offsets_include_daylight_saving() {
        let offset =
            |name: &str, utc: i64| to_local(utc, zone(find_place(name).unwrap().1).as_ref()) - utc;
        let (january, july) = (1_736_899_200, 1_752_537_600);
        assert_eq!(offset("New York", january), -5 * 3600);
        assert_eq!(offset("New York", july), -4 * 3600);
        assert_eq!(offset("London", july), 3600);
        assert_eq!(offset("Hanoi", july), 7 * 3600);
        assert_eq!(offset("Mumbai", january), 5 * 3600 + 1800);
        assert_eq!(offset("Sydney", january), 11 * 3600);
    }

    #[test]
    fn reads_clock_times() {
        for (text, seconds) in [
            ("5pm", 17 * 3600),
            ("5:30 pm", 17 * 3600 + 1800),
            ("12am", 0),
            ("12pm", 12 * 3600),
            ("17:05", 17 * 3600 + 300),
            ("noon", 12 * 3600),
        ] {
            assert_eq!(parse_clock(text), Some(seconds), "{text}");
        }
        for bad in ["25:00", "13pm", "5:99", "", "abc", "1:2:3:4"] {
            assert_eq!(parse_clock(bad), None, "{bad}");
        }
    }

    #[test]
    fn converts_between_places() {
        let now = 1_752_537_600;
        let mut rows = Vec::new();
        assert!(convert("5pm london in tokyo", now, &mut rows));
        assert_eq!(rows.remove(0).into_payload(), "01:00");
        let mut rows = Vec::new();
        assert!(convert("9:30 am new york to hanoi", now, &mut rows));
        assert_eq!(rows.remove(0).into_payload(), "20:30");
        for other in [
            "5 apples in basket",
            "100 usd to vnd",
            "2 + 2",
            "5pm nowhereville",
        ] {
            assert!(!convert(other, now, &mut Vec::new()), "{other}");
        }
    }
}
