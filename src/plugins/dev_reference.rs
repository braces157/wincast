//! Lookup tables: HTTP codes, ports, MIME types, shortcuts, countries, elements and ASCII.
//!
//! The tables are tab-separated text inside the program file. Windows pages them in when they
//! are first searched, and nothing is parsed ahead of time.

use super::provider::{starts_with_ci, words_match};
use super::{Ask, Row};

const HTTP: &str = include_str!("data/http.tsv");
const PORTS: &str = include_str!("data/ports.tsv");
const MIME: &str = include_str!("data/mime.tsv");
const SHORTCUTS: &str = include_str!("data/shortcuts.tsv");
const COUNTRIES: &str = include_str!("data/countries.tsv");
const ELEMENTS: &str = include_str!("data/elements.tsv");

fn table(text: &'static str) -> impl Iterator<Item = Vec<&'static str>> {
    text.lines().map(|line| line.split('\t').collect())
}

pub(super) fn http_rows(ask: &Ask, out: &mut Vec<Row>) {
    for row in table(HTTP) {
        let [code, name, about] = row[..] else {
            continue;
        };
        if code.starts_with(ask.text) || words_match(ask.text, name, about) {
            let class = match code.as_bytes()[0] {
                b'1' => "Informational",
                b'2' => "Success",
                b'3' => "Redirect",
                b'4' => "Client error",
                _ => "Server error",
            };
            out.push(
                Row::copy(format!("{code} {name}"), about, format!("{code} {name}"))
                    .text(about)
                    .meta("Class", class),
            );
        }
    }
}

pub(super) fn port_rows(ask: &Ask, out: &mut Vec<Row>) {
    for row in table(PORTS) {
        let [port, name] = row[..] else {
            continue;
        };
        if port.starts_with(ask.text) || words_match(ask.text, name, "") {
            out.push(Row::copy(
                format!("{port}  {name}"),
                "Usual service on this port",
                port,
            ));
        }
    }
}

pub(super) fn mime_rows(ask: &Ask, out: &mut Vec<Row>) {
    let wanted = ask.text.trim_start_matches(['.', '*']);
    let mut later = Vec::new();
    for row in table(MIME) {
        let [extension, kind] = row[..] else {
            continue;
        };
        let answer = || Row::copy(kind, format!(".{extension} files"), kind);
        if extension == wanted {
            out.push(answer());
        } else if starts_with_ci(extension, wanted) || kind.contains(wanted) {
            later.push(answer());
        }
    }
    out.append(&mut later);
}

pub(super) fn shortcut_rows(ask: &Ask, out: &mut Vec<Row>) {
    let compact = ask.text.replace(' ', "");
    for row in table(SHORTCUTS) {
        let [keys, about, more] = row[..] else {
            continue;
        };
        if starts_with_ci(keys, &compact) || words_match(ask.text, about, more) {
            out.push(Row::copy(about, keys, keys).meta("Keys", keys));
        }
    }
}

pub(super) fn country_rows(ask: &Ask, out: &mut Vec<Row>) {
    let dial = ask.text.trim_start_matches('+');
    let is_dial = !dial.is_empty() && dial.bytes().all(|b| b.is_ascii_digit() || b == b'-');
    let mut later = Vec::new();
    for row in table(COUNTRIES) {
        let [
            name,
            two,
            three,
            code,
            currency,
            currency_name,
            capital,
            domain,
        ] = row[..]
        else {
            continue;
        };
        let exact = [two, three, currency]
            .iter()
            .any(|id| id.eq_ignore_ascii_case(ask.text))
            || domain == ask.text;
        let found = if is_dial {
            code.starts_with(dial)
        } else {
            exact || words_match(ask.text, name, &format!("{capital} {currency_name}"))
        };
        if !found {
            continue;
        }
        let dialing = if code.is_empty() {
            String::new()
        } else {
            format!("+{code}")
        };
        let facts = [dialing.as_str(), currency, capital];
        let summary: Vec<&str> = facts.into_iter().filter(|fact| !fact.is_empty()).collect();
        let answer = Row::copy(name, summary.join(" · "), &dialing)
            .text(format!("{} {name}", flag(two)))
            .meta("Capital", capital)
            .meta("Calling code", &dialing)
            .meta("Currency", format!("{currency_name} ({currency})"))
            .meta("ISO codes", format!("{two}, {three}"))
            .meta("Domain", domain);
        if exact || starts_with_ci(name, ask.text) {
            out.push(answer);
        } else {
            later.push(answer);
        }
    }
    out.append(&mut later);
}

fn flag(code: &str) -> String {
    const REGIONAL_A: u32 = 0x1F1E6;
    code.bytes()
        .filter_map(|letter| char::from_u32(REGIONAL_A + u32::from(letter.wrapping_sub(b'A'))))
        .collect()
}

pub(super) fn element_rows(ask: &Ask, out: &mut Vec<Row>) {
    let mut later = Vec::new();
    for row in table(ELEMENTS) {
        let [number, symbol, name, weight, group, state, electrons, year] = row[..] else {
            continue;
        };
        let exact = number == ask.text || symbol.eq_ignore_ascii_case(ask.text);
        if !exact && !words_match(ask.text, name, group) {
            continue;
        }
        let answer = Row::copy(
            format!("{symbol}  {name}"),
            format!("Number {number} · {weight} u · {group}"),
            weight,
        )
        .meta("Number", number)
        .meta("Weight", format!("{weight} u"))
        .meta("Group", group)
        .meta("State", state)
        .meta("Electrons", electrons)
        .meta("Discovered", year);
        if exact {
            out.push(answer)
        } else {
            later.push(answer)
        }
    }
    out.append(&mut later);
}

pub(super) fn ascii_rows(ask: &Ask, out: &mut Vec<Row>) {
    const CONTROL: [&str; 33] = [
        "NUL", "SOH", "STX", "ETX", "EOT", "ENQ", "ACK", "BEL", "BS", "TAB", "LF", "VT", "FF",
        "CR", "SO", "SI", "DLE", "DC1", "DC2", "DC3", "DC4", "NAK", "SYN", "ETB", "CAN", "EM",
        "SUB", "ESC", "FS", "GS", "RS", "US", "Space",
    ];
    let name = |code: u8| match code {
        0..=32 => CONTROL[usize::from(code)].to_owned(),
        127 => "DEL".to_owned(),
        _ => char::from(code).to_string(),
    };
    let row = |code: u8| {
        Row::copy(
            format!("{}  {}", code, name(code)),
            format!("0x{code:02X} · 0o{code:03o} · 0b{code:08b}"),
            code.to_string(),
        )
    };
    let wanted = ask.text;
    if wanted.is_empty() {
        out.extend((32..127).map(row));
        return;
    }
    let mut single = wanted.chars();
    if let (Some(only), None) = (single.next(), single.next())
        && only.is_ascii()
    {
        out.push(row(only as u8));
    }
    let number = wanted.strip_prefix("0x").map_or_else(
        || wanted.parse().ok(),
        |hex| u8::from_str_radix(hex, 16).ok(),
    );
    if let Some(code) = number.filter(u8::is_ascii) {
        out.push(row(code));
    }
    if wanted.len() > 1 {
        out.extend(
            (0..128)
                .filter(|code| name(*code).eq_ignore_ascii_case(wanted))
                .map(row),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_well_formed() {
        for (name, text, columns, rows) in [
            ("http", HTTP, 3, 60),
            ("ports", PORTS, 2, 90),
            ("mime", MIME, 2, 120),
            ("shortcuts", SHORTCUTS, 3, 70),
            ("countries", COUNTRIES, 8, 240),
            ("elements", ELEMENTS, 8, 118),
        ] {
            let lines: Vec<_> = table(text).collect();
            assert!(lines.len() >= rows, "{name} has {} rows", lines.len());
            for line in &lines {
                assert_eq!(line.len(), columns, "{name}: {line:?}");
            }
            let mut keys: Vec<_> = lines.iter().map(|line| line[0]).collect();
            keys.sort_unstable();
            keys.dedup();
            assert_eq!(keys.len(), lines.len(), "{name} repeats a key");
        }
    }

    #[test]
    fn flags_are_regional_letters() {
        assert_eq!(flag("VN"), "🇻🇳");
    }
}
