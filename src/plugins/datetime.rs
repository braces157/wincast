//! Date arithmetic, calendars and Unix time, in the time zone Windows is set to.

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, SystemTimeToTzSpecificLocalTimeEx,
    TzSpecificLocalTimeToSystemTimeEx,
};

use super::provider::starts_with_ci;
use super::{Ask, Row};
use crate::core::{civil_from_days, now_epoch_secs};

pub(super) const DAY: i64 = 86_400;
const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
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

/// Days since 1970-01-01 of a calendar date.
pub(super) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let shifted = (month + 9) % 12;
    let doy = (153 * shifted + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn to_systemtime(seconds: i64) -> Option<SYSTEMTIME> {
    let (year, month, day) = civil_from_days(seconds.div_euclid(DAY));
    let clock = seconds.rem_euclid(DAY);
    (1601..=9999).contains(&year).then_some(SYSTEMTIME {
        wYear: year as u16,
        wMonth: month as u16,
        wDayOfWeek: 0,
        wDay: day as u16,
        wHour: (clock / 3600) as u16,
        wMinute: (clock / 60 % 60) as u16,
        wSecond: (clock % 60) as u16,
        wMilliseconds: 0,
    })
}

fn from_systemtime(time: &SYSTEMTIME) -> i64 {
    days_from_civil(time.wYear.into(), time.wMonth.into(), time.wDay.into()) * DAY
        + i64::from(time.wHour) * 3600
        + i64::from(time.wMinute) * 60
        + i64::from(time.wSecond)
}

/// Wall-clock seconds in `zone` (or the PC's zone) for a UTC instant, daylight saving included.
pub(super) fn to_local(utc: i64, zone: Option<&DYNAMIC_TIME_ZONE_INFORMATION>) -> i64 {
    let Some(input) = to_systemtime(utc) else {
        return utc;
    };
    let mut output = SYSTEMTIME::default();
    let zone = zone.map(|zone| zone as *const _);
    // SAFETY: Every pointer refers to a live value for the duration of the call.
    match unsafe { SystemTimeToTzSpecificLocalTimeEx(zone, &input, &mut output) } {
        Ok(()) => from_systemtime(&output),
        Err(_) => utc,
    }
}

/// The UTC instant at which clocks in `zone` show `local`.
pub(super) fn to_utc(local: i64, zone: Option<&DYNAMIC_TIME_ZONE_INFORMATION>) -> i64 {
    let Some(input) = to_systemtime(local) else {
        return local;
    };
    let mut output = SYSTEMTIME::default();
    let zone = zone.map(|zone| zone as *const _);
    // SAFETY: Every pointer refers to a live value for the duration of the call.
    match unsafe { TzSpecificLocalTimeToSystemTimeEx(zone, &input, &mut output) } {
        Ok(()) => from_systemtime(&output),
        Err(_) => local,
    }
}

pub(super) fn today() -> i64 {
    to_local(now_epoch_secs(), None).div_euclid(DAY)
}

pub(super) fn weekday(days: i64) -> &'static str {
    WEEKDAYS[(days + 4).rem_euclid(7) as usize]
}

pub(super) fn iso_date(days: i64) -> String {
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

pub(super) fn long_date(days: i64) -> String {
    let (year, month, day) = civil_from_days(days);
    format!(
        "{}, {} {day}, {year}",
        weekday(days),
        MONTHS[(month - 1) as usize]
    )
}

pub(super) fn clock(local: i64) -> String {
    let seconds = local.rem_euclid(DAY);
    format!("{:02}:{:02}", seconds / 3600, seconds / 60 % 60)
}

pub(super) fn format_local(utc: i64) -> String {
    let local = to_local(utc, None);
    format!("{} {}", iso_date(local.div_euclid(DAY)), clock(local))
}

fn iso_utc(utc: i64) -> String {
    let seconds = utc.rem_euclid(DAY);
    format!(
        "{}T{}:{:02}Z",
        iso_date(utc.div_euclid(DAY)),
        clock(utc),
        seconds % 60
    )
}

/// ISO 8601 week: week 1 holds the year's first Thursday.
fn iso_week(days: i64) -> (i64, i64) {
    let monday = days - (days + 3).rem_euclid(7);
    let thursday = monday + 3;
    let (year, ..) = civil_from_days(thursday);
    (year, (thursday - days_from_civil(year, 1, 1)) / 7 + 1)
}

fn plural(count: i64, unit: &str) -> String {
    let s = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{s}")
}

pub(super) fn duration_text(seconds: i64) -> String {
    let (days, hours, minutes, secs) = (
        seconds / DAY,
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60,
    );
    let parts = [(days, "d"), (hours, "h"), (minutes, "min"), (secs, "sec")];
    let shown: Vec<String> = parts
        .into_iter()
        .skip_while(|(count, _)| *count == 0)
        .take(2)
        .filter(|(count, _)| *count > 0)
        .map(|(count, unit)| format!("{count} {unit}"))
        .collect();
    if shown.is_empty() {
        "0 sec".into()
    } else {
        shown.join(" ")
    }
}

/// `3 days ago` or `in 2 hours`.
pub(super) fn ago(then: i64, now: i64) -> String {
    let gap = (then - now).abs();
    let text = match gap {
        0..60 => return "just now".into(),
        60..3600 => plural(gap / 60, "minute"),
        3600..DAY => plural(gap / 3600, "hour"),
        _ if gap < 60 * DAY => plural(gap / DAY, "day"),
        _ if gap < 730 * DAY => plural(gap / (30 * DAY), "month"),
        _ => plural(gap / (365 * DAY), "year"),
    };
    if then > now {
        format!("in {text}")
    } else {
        format!("{text} ago")
    }
}

fn days_away(days: i64, today: i64) -> String {
    match days - today {
        0 => "today".into(),
        1 => "tomorrow".into(),
        -1 => "yesterday".into(),
        gap if gap > 0 => format!("in {gap} days"),
        gap => format!("{} days ago", -gap),
    }
}

fn last_day(year: i64, month: i64) -> i64 {
    let (next_year, next) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    days_from_civil(next_year, next, 1) - days_from_civil(year, month, 1)
}

fn add_months(days: i64, months: i64) -> i64 {
    let (year, month, day) = civil_from_days(days);
    let index = year * 12 + month - 1 + months;
    let (year, month) = (index.div_euclid(12), index.rem_euclid(12) + 1);
    days_from_civil(year, month, day.min(last_day(year, month)))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Unit {
    Days(i64),
    Weekdays,
    Months(i64),
}

fn parse_unit(text: &str) -> Option<Unit> {
    Some(match text {
        "d" | "day" | "days" => Unit::Days(1),
        "w" | "wk" | "week" | "weeks" => Unit::Days(7),
        "weekday" | "weekdays" | "workday" | "workdays" => Unit::Weekdays,
        "mo" | "month" | "months" => Unit::Months(1),
        "y" | "yr" | "year" | "years" => Unit::Months(12),
        _ => return None,
    })
}

fn add_span(days: i64, count: i64, unit: Unit) -> Option<i64> {
    const FARTHEST: i64 = 3_000_000;
    if count.abs() > FARTHEST {
        return None;
    }
    Some(match unit {
        Unit::Days(length) => days + count * length,
        Unit::Months(length) => add_months(days, count * length),
        Unit::Weekdays => {
            if count.abs() > 10_000 {
                return None;
            }
            let mut left = count.abs();
            let mut day = days;
            while left > 0 {
                day += count.signum();
                if is_weekday(day) {
                    left -= 1;
                }
            }
            day
        }
    })
}

fn is_weekday(days: i64) -> bool {
    !matches!((days + 4).rem_euclid(7), 0 | 6)
}

/// `45d`, `+3 weeks`, `- 2 months`: a signed count and its unit.
fn parse_span(text: &str) -> Option<(i64, Unit)> {
    let compact: String = text.split_whitespace().collect::<Vec<_>>().concat();
    let (sign, rest) = match compact.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, compact.strip_prefix('+').unwrap_or(&compact)),
    };
    let split = rest.find(|c: char| !c.is_ascii_digit())?;
    let (digits, unit) = rest.split_at(split);
    Some((sign * digits.parse::<i64>().ok()?, parse_unit(unit)?))
}

fn month_number(word: &str) -> Option<i64> {
    (word.len() >= 3)
        .then(|| MONTHS.iter().position(|month| starts_with_ci(month, word)))
        .flatten()
        .map(|index| index as i64 + 1)
}

/// Whether `4/5/2025` means 4 May, from the short date format chosen in Windows.
fn day_comes_first() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::w;
    let mut buffer = [0u16; 4];
    let mut size = size_of_val(&buffer) as u32;
    // SAFETY: `size` is the byte length of `buffer`, which outlives the call.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\International"),
            w!("iDate"),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    status.is_err() || buffer[0] != u16::from(b'0')
}

pub(super) fn parse_date(text: &str, today: i64) -> Option<i64> {
    let text = text
        .trim()
        .trim_end_matches(['?', '.'])
        .to_ascii_lowercase();
    let (this_year, ..) = civil_from_days(today);
    // The next time a yearly date comes around.
    let upcoming = |month: i64, day: i64| {
        let this = days_from_civil(this_year, month, day);
        if this >= today {
            this
        } else {
            days_from_civil(this_year + 1, month, day)
        }
    };
    match text.as_str() {
        "today" | "now" => return Some(today),
        "tomorrow" => return Some(today + 1),
        "yesterday" => return Some(today - 1),
        "christmas" | "xmas" => return Some(upcoming(12, 25)),
        "new year" | "new years" | "new year's" => return Some(upcoming(1, 1)),
        "halloween" => return Some(upcoming(10, 31)),
        "valentine" | "valentines" | "valentine's day" => return Some(upcoming(2, 14)),
        _ => {}
    }
    let name = text.strip_prefix("next ").unwrap_or(&text);
    if name.len() >= 3
        && let Some(target) = WEEKDAYS.iter().position(|day| starts_with_ci(day, name))
    {
        let ahead = (target as i64 - (today + 4)).rem_euclid(7);
        return Some(today + if ahead == 0 { 7 } else { ahead });
    }

    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | '/' | '.' | ','))
        .filter(|word| !word.is_empty())
        .collect();
    let number = |word: &str| {
        word.trim_end_matches(char::is_alphabetic)
            .parse::<i64>()
            .ok()
            .filter(|_| word.starts_with(|c: char| c.is_ascii_digit()))
    };
    let (year, month, day) = match words.as_slice() {
        [y, m, d] if y.len() == 4 && number(y).is_some() && number(m).is_some() => {
            (number(y)?, number(m)?, number(d)?)
        }
        [a, b, y] if y.len() == 4 && month_number(a).is_some() => {
            (number(y)?, month_number(a)?, number(b)?)
        }
        [a, b, y] if y.len() == 4 && month_number(b).is_some() => {
            (number(y)?, month_number(b)?, number(a)?)
        }
        [a, b, y] if y.len() == 4 => {
            let (first, second) = (number(a)?, number(b)?);
            let day_first = first > 12 || (second <= 12 && day_comes_first());
            if day_first {
                (number(y)?, second, first)
            } else {
                (number(y)?, first, second)
            }
        }
        [a, b] if month_number(a).is_some() && number(b).is_some_and(|day| day <= 31) => {
            return valid_date(this_year, month_number(a)?, number(b)?)
                .map(|_| upcoming(month_number(a).unwrap_or(1), number(b).unwrap_or(1)));
        }
        [a, b] if month_number(b).is_some() && number(a).is_some_and(|day| day <= 31) => {
            return valid_date(this_year, month_number(b)?, number(a)?)
                .map(|_| upcoming(month_number(b).unwrap_or(1), number(a).unwrap_or(1)));
        }
        _ => return None,
    };
    valid_date(year, month, day)
}

fn valid_date(year: i64, month: i64, day: i64) -> Option<i64> {
    ((1601..=9999).contains(&year)
        && (1..=12).contains(&month)
        && (1..=last_day(year, month)).contains(&day))
    .then(|| days_from_civil(year, month, day))
}

pub(super) fn date_rows(ask: &Ask, out: &mut Vec<Row>) {
    let today = today();
    if ask.text.is_empty() {
        push_date(today, today, out);
    } else if !answer_date(ask.text, today, out) {
        out.push(Row::hint(
            format!("Could not read “{}” as a date", ask.text),
            "Try +45 days, 2025-12-31, days until christmas, or 1 jan to 4 jul",
            "date ",
        ));
    }
}

/// Recognizes `days until christmas`, `45 days from now` and `3 weeks ago`.
pub(super) fn date_root(ask: &Ask, out: &mut Vec<Row>) {
    let text = ask.text.to_ascii_lowercase();
    let asks = ["days until ", "days till ", "days since ", "days to "]
        .iter()
        .any(|start| text.starts_with(start))
        || (text.starts_with(|c: char| c.is_ascii_digit())
            && [" from now", " from today", " ago"]
                .iter()
                .any(|end| text.ends_with(end)));
    if asks {
        answer_date(&text, today(), out);
    }
}

fn answer_date(text: &str, today: i64, out: &mut Vec<Row>) -> bool {
    let text = text.trim().to_ascii_lowercase();
    for start in [
        "days until ",
        "days till ",
        "days since ",
        "days to ",
        "until ",
        "since ",
    ] {
        if let Some(date) = text
            .strip_prefix(start)
            .and_then(|rest| parse_date(rest, today))
        {
            push_gap(today, date, out);
            return true;
        }
    }
    for middle in [" to ", " until ", " - ", " and "] {
        if let Some((from, to)) = text.split_once(middle)
            && let (Some(from), Some(to)) = (
                parse_date(from.strip_prefix("between ").unwrap_or(from), today),
                parse_date(to, today),
            )
        {
            push_gap(from, to, out);
            return true;
        }
    }
    let (spoken, sign) = if let Some(rest) = text.strip_suffix(" ago") {
        (rest, -1)
    } else {
        let rest = text
            .strip_suffix(" from now")
            .or_else(|| text.strip_suffix(" from today"))
            .unwrap_or(&text);
        (rest.strip_prefix("in ").unwrap_or(rest), 1)
    };
    if let Some((count, unit)) = parse_span(spoken)
        && let Some(date) = add_span(today, count * sign, unit)
    {
        push_date(date, today, out);
        return true;
    }
    if let Some(date) = parse_date(&text, today) {
        push_date(date, today, out);
        return true;
    }
    // `2025-01-31 + 1 month`
    for (index, _) in text
        .match_indices(['+', '-'])
        .filter(|(index, _)| *index > 0)
    {
        if let (Some(date), Some((count, unit))) = (
            parse_date(&text[..index], today),
            parse_span(&text[index..]),
        ) && let Some(result) = add_span(date, count, unit)
        {
            push_date(result, today, out);
            return true;
        }
    }
    false
}

fn push_date(days: i64, today: i64, out: &mut Vec<Row>) {
    let (year, week) = iso_week(days);
    let (civil_year, ..) = civil_from_days(days);
    let day_of_year = days - days_from_civil(civil_year, 1, 1) + 1;
    out.push(
        Row::value(long_date(days), days_away(days, today))
            .meta("ISO date", iso_date(days))
            .meta("Week", format!("{week} of {year}"))
            .meta("Day of year", day_of_year.to_string())
            .meta("Distance", days_away(days, today)),
    );
    out.push(Row::value(iso_date(days), "ISO date"));
    out.push(Row::value(
        format!("Week {week}"),
        format!("ISO week of {year} · day {day_of_year} of the year"),
    ));
}

fn push_gap(from: i64, to: i64, out: &mut Vec<Row>) {
    let (first, last) = (from.min(to), from.max(to));
    let total = last - first;
    let weekdays = (first..last.min(first + 40_000))
        .filter(|day| is_weekday(*day))
        .count();
    let mut months = 0;
    while add_months(first, months + 1) <= last && months < 100_000 {
        months += 1;
    }
    let left = last - add_months(first, months);
    let calendar = [(months / 12, "year"), (months % 12, "month"), (left, "day")]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, unit)| plural(count, unit))
        .collect::<Vec<_>>()
        .join(", ");
    let span = format!("{} to {}", iso_date(first), iso_date(last));
    out.push(
        Row::value(plural(total, "day"), &span)
            .meta("From", long_date(first))
            .meta("To", long_date(last))
            .meta("Weekdays", weekdays.to_string())
            .meta(
                "Weeks",
                format!(
                    "{} and {}",
                    plural(total / 7, "week"),
                    plural(total % 7, "day")
                ),
            ),
    );
    if total >= 7 {
        out.push(Row::value(
            format!(
                "{}, {}",
                plural(total / 7, "week"),
                plural(total % 7, "day")
            ),
            &span,
        ));
    }
    if !calendar.is_empty() && months > 0 {
        out.push(Row::value(calendar, &span));
    }
    out.push(Row::value(
        plural(weekdays as i64, "weekday"),
        "Monday to Friday, holidays not removed",
    ));
}

/// `age 1999-05-04`
pub(super) fn age_rows(ask: &Ask, out: &mut Vec<Row>) {
    let today = today();
    let Some(born) = parse_date(ask.text, today).filter(|born| *born <= today) else {
        return;
    };
    let mut years = 0;
    while add_months(born, (years + 1) * 12) <= today {
        years += 1;
    }
    let next = add_months(born, (years + 1) * 12);
    out.push(
        Row::value(
            format!("{} old", plural(years, "year")),
            format!("Born on {}", long_date(born)),
        )
        .meta("Born", long_date(born))
        .meta("Days", (today - born).to_string())
        .meta(
            "Next birthday",
            format!("{}, {}", iso_date(next), days_away(next, today)),
        ),
    );
    out.push(Row::value(plural(today - born, "day"), "Days since birth"));
    out.push(Row::value(
        long_date(next),
        format!("Birthday number {}, {}", years + 1, days_away(next, today)),
    ));
}

/// `cal`, `cal march`, `cal 2025-07`, `cal jul 2026`
pub(super) fn calendar_rows(ask: &Ask, out: &mut Vec<Row>) {
    let today = today();
    let (mut year, mut month, _) = civil_from_days(today);
    for word in ask
        .text
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | '/'))
    {
        if let Some(named) = month_number(word) {
            month = named;
        } else if let Ok(number) = word.parse::<i64>() {
            match number {
                1..=12 => month = number,
                1601..=9999 => year = number,
                _ => return,
            }
        }
    }
    let first = days_from_civil(year, month, 1);
    for offset in [0, 1, 2, -1] {
        let start = add_months(first, offset);
        let (year, month, _) = civil_from_days(start);
        let grid = month_grid(year, month, today);
        let (_, week) = iso_week(start);
        out.push(
            Row::copy(
                format!("{} {year}", MONTHS[(month - 1) as usize]),
                format!(
                    "{} days, starts on {}, week {week}",
                    last_day(year, month),
                    weekday(start)
                ),
                &grid,
            )
            .code(&grid),
        );
    }
}

fn month_grid(year: i64, month: i64, today: i64) -> String {
    let first = days_from_civil(year, month, 1);
    let lead = (first + 3).rem_euclid(7);
    let mut grid = String::from(" Mo  Tu  We  Th  Fr  Sa  Su\n");
    grid.push_str(&"    ".repeat(lead as usize));
    for day in 0..last_day(year, month) {
        let date = first + day;
        // The current day is bracketed because the preview is plain text.
        let (open, close) = if date == today {
            ('[', ']')
        } else {
            (' ', ' ')
        };
        grid.push_str(&format!("{open}{:>2}{close}", day + 1));
        if (lead + day) % 7 == 6 {
            grid.push('\n');
        }
    }
    grid.trim_end_matches([' ', '\n']).to_owned()
}

pub(super) fn epoch_rows(ask: &Ask, out: &mut Vec<Row>) {
    let now = now_epoch_secs();
    let seconds = if ask.text.is_empty() {
        now
    } else if let Ok(number) = ask.text.replace(['_', ','], "").parse::<i64>() {
        match number.unsigned_abs() {
            0..100_000_000_000 => number,
            100_000_000_000..100_000_000_000_000 => number.div_euclid(1_000),
            100_000_000_000_000..100_000_000_000_000_000 => number.div_euclid(1_000_000),
            _ => number.div_euclid(1_000_000_000),
        }
    } else {
        let (date, time) = ask
            .text
            .split_once(['T', 't', ' '])
            .unwrap_or((ask.text, ""));
        let Some(days) = parse_date(date, today()) else {
            return;
        };
        let clock = super::zones::parse_clock(time).unwrap_or(0);
        to_utc(days * DAY + clock, None)
    };
    let local = to_local(seconds, None);
    let distance = ago(seconds, now);
    out.push(Row::value(
        seconds.to_string(),
        format!("Unix seconds · {distance}"),
    ));
    out.push(Row::value(format!("{seconds}000"), "Unix milliseconds"));
    out.push(Row::value(
        format!("{}, {}", long_date(local.div_euclid(DAY)), clock(local)),
        "Local time",
    ));
    out.push(Row::value(iso_utc(seconds), "ISO 8601, UTC"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> i64 {
        parse_date(text, days_from_civil(2026, 12, 25)).unwrap_or_else(|| panic!("{text}"))
    }

    #[test]
    fn civil_dates_round_trip() {
        for days in (-130_000..130_000).step_by(37) {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(weekday(0), "Thursday");
        assert_eq!(weekday(days_from_civil(2026, 12, 25)), "Friday");
    }

    #[test]
    fn iso_weeks_follow_the_first_thursday_rule() {
        for (date, week) in [
            ((2021, 1, 3), (2020, 53)),
            ((2021, 1, 4), (2021, 1)),
            ((2024, 12, 30), (2025, 1)),
            ((2026, 12, 25), (2026, 52)),
        ] {
            assert_eq!(iso_week(days_from_civil(date.0, date.1, date.2)), week);
        }
    }

    #[test]
    fn reads_common_date_forms() {
        let expected = days_from_civil(2025, 7, 4);
        for text in [
            "2025-07-04",
            "2025/7/4",
            "jul 4 2025",
            "4 July 2025",
            "July 4th, 2025",
        ] {
            assert_eq!(day(text), expected, "{text}");
        }
        assert_eq!(day("31/12/2025"), days_from_civil(2025, 12, 31));
        assert_eq!(day("12/31/2025"), days_from_civil(2025, 12, 31));
        assert_eq!(day("christmas"), days_from_civil(2026, 12, 25));
        assert_eq!(day("1 jan"), days_from_civil(2027, 1, 1));
        assert_eq!(day("friday"), days_from_civil(2027, 1, 1));
        assert_eq!(day("sat"), days_from_civil(2026, 12, 26));
        for bad in ["2025-02-30", "2025-13-01", "hello", "", "31 feb", "12"] {
            assert_eq!(parse_date(bad, 20_000), None, "{bad}");
        }
    }

    #[test]
    fn month_arithmetic_clamps_to_the_last_day() {
        let jan_31 = days_from_civil(2024, 1, 31);
        assert_eq!(iso_date(add_months(jan_31, 1)), "2024-02-29");
        assert_eq!(iso_date(add_months(jan_31, 13)), "2025-02-28");
        assert_eq!(iso_date(add_months(jan_31, -2)), "2023-11-30");
        let friday = days_from_civil(2026, 12, 25);
        assert_eq!(
            iso_date(add_span(friday, 1, Unit::Weekdays).unwrap()),
            "2026-12-28"
        );
        assert_eq!(add_span(friday, i64::MAX, Unit::Days(7)), None);
    }

    #[test]
    fn answers_spoken_questions() {
        let today = days_from_civil(2026, 12, 25);
        let first = |text: &str| {
            let mut rows = Vec::new();
            assert!(answer_date(text, today, &mut rows), "{text}");
            rows.remove(0).into_payload()
        };
        assert_eq!(first("+45 days"), "Monday, February 8, 2027");
        assert_eq!(first("3 weeks ago"), "Friday, December 4, 2026");
        assert_eq!(first("days until 2027-01-01"), "7 days");
        assert_eq!(first("2024-01-01 to 2024-12-31"), "365 days");
        assert_eq!(first("2025-01-31 + 1 month"), "Friday, February 28, 2025");
        assert!(!answer_date("banana", today, &mut Vec::new()));
    }

    #[test]
    fn calendar_grid_lines_up() {
        let grid = month_grid(2026, 2, 0);
        // A heading, then five weeks: the 1st is alone on a Sunday.
        assert_eq!(grid.lines().count(), 6);
        assert_eq!(grid.lines().nth(1).unwrap().trim(), "1");
        assert!(month_grid(2026, 12, days_from_civil(2026, 12, 25)).contains("[25]"));
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(duration_text(0), "0 sec");
        assert_eq!(duration_text(65), "1 min 5 sec");
        assert_eq!(duration_text(4_000), "1 h 6 min");
        assert_eq!(duration_text(90_000), "1 d 1 h");
        assert_eq!(ago(1_000, 1_000 + 7_200), "2 hours ago");
        assert_eq!(ago(1_000 + 86_400, 1_000), "in 1 day");
    }

    #[test]
    fn windows_zone_conversion_round_trips() {
        for utc in [0, 1_700_000_000, 1_750_000_000] {
            assert_eq!(to_utc(to_local(utc, None), None), utc);
        }
    }
}
