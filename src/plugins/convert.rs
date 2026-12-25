//! Number bases, Roman numerals, numbers in words, CSS units and aspect ratios.

use super::{Ask, Row};

pub(super) fn base_rows(ask: &Ask, out: &mut Vec<Row>) {
    let text = ask.text;
    let parsed = match ask.trigger {
        "bin" => u128::from_str_radix(&clean(text, "0b"), 2).ok(),
        "oct" => u128::from_str_radix(&clean(text, "0o"), 8).ok(),
        "hex" => u128::from_str_radix(&clean(text, "0x"), 16).ok(),
        _ => parse_number(text),
    };
    match parsed {
        Some(value) => push_bases(value, out),
        None if !text.is_empty() => out.push(Row::hint(
            format!("“{text}” is not a whole number"),
            "Try 255, 0xff, 0b1010 or 0o17",
            "base ",
        )),
        None => {}
    }
}

/// Recognizes `0xff`, `0b1010` and `0o17` on their own.
pub(super) fn base_root(ask: &Ask, out: &mut Vec<Row>) {
    let prefixed = ask
        .text
        .get(..2)
        .is_some_and(|head| ["0x", "0b", "0o"].contains(&head.to_ascii_lowercase().as_str()));
    if prefixed && let Some(value) = parse_number(ask.text) {
        push_bases(value, out);
    }
}

fn clean(text: &str, prefix: &str) -> String {
    let lower = text.to_ascii_lowercase();
    lower
        .strip_prefix(prefix)
        .unwrap_or(&lower)
        .replace(['_', ' ', ','], "")
}

fn parse_number(text: &str) -> Option<u128> {
    let lower = text.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16), ("0b", 2), ("0o", 8)] {
        if lower.starts_with(prefix) {
            return u128::from_str_radix(&clean(text, prefix), radix).ok();
        }
    }
    clean(text, "").parse().ok()
}

fn push_bases(value: u128, out: &mut Vec<Row>) {
    out.push(Row::value(value.to_string(), "Decimal"));
    out.push(Row::value(format!("0x{value:X}"), "Hexadecimal"));
    out.push(Row::value(group_bits(value), "Binary"));
    out.push(Row::value(format!("0o{value:o}"), "Octal"));
    if let Ok(narrow) = u64::try_from(value)
        && narrow > i64::MAX as u64
    {
        out.push(Row::value(
            (narrow as i64).to_string(),
            "As a signed 64-bit integer",
        ));
    } else if let Ok(narrow) = u32::try_from(value)
        && narrow > i32::MAX as u32
    {
        out.push(Row::value(
            (narrow as i32).to_string(),
            "As a signed 32-bit integer",
        ));
    }
}

fn group_bits(value: u128) -> String {
    let bits = format!("{value:b}");
    let width = bits.len().div_ceil(4) * 4;
    let padded = format!("{bits:0>width$}");
    let groups: Vec<&str> = (0..width)
        .step_by(4)
        .map(|at| &padded[at..at + 4])
        .collect();
    format!("0b{}", groups.join("_"))
}

pub(super) fn roman_rows(ask: &Ask, out: &mut Vec<Row>) {
    if let Ok(number) = ask.text.replace(',', "").parse::<u32>() {
        match to_roman(number) {
            Some(roman) => out.push(Row::value(roman, format!("{number} in Roman numerals"))),
            None => out.push(Row::hint(
                "Roman numerals run from 1 to 3999",
                "Try a smaller number",
                "roman ",
            )),
        }
    } else if let Some(number) = from_roman(ask.text) {
        out.push(Row::value(
            number.to_string(),
            format!("Value of {}", ask.text.to_uppercase()),
        ));
    }
}

const ROMAN: [(u32, &str); 13] = [
    (1000, "M"),
    (900, "CM"),
    (500, "D"),
    (400, "CD"),
    (100, "C"),
    (90, "XC"),
    (50, "L"),
    (40, "XL"),
    (10, "X"),
    (9, "IX"),
    (5, "V"),
    (4, "IV"),
    (1, "I"),
];

fn to_roman(mut number: u32) -> Option<String> {
    if !(1..=3999).contains(&number) {
        return None;
    }
    let mut out = String::new();
    for (value, digits) in ROMAN {
        while number >= value {
            out.push_str(digits);
            number -= value;
        }
    }
    Some(out)
}

fn from_roman(text: &str) -> Option<u32> {
    let upper = text.trim().to_uppercase();
    let mut rest = upper.as_str();
    let mut total = 0u32;
    for (value, digits) in ROMAN {
        while let Some(after) = rest.strip_prefix(digits) {
            total += value;
            rest = after;
        }
    }
    // Writing the value back rejects malformed input such as IIII or VX.
    (rest.is_empty() && to_roman(total).as_deref() == Some(&upper)).then_some(total)
}

pub(super) fn words_rows(ask: &Ask, out: &mut Vec<Row>) {
    let text = ask.text.replace([',', '$', ' '], "");
    let (whole, cents) = text.split_once('.').unwrap_or((&text, ""));
    let Ok(number) = whole.parse::<u64>() else {
        return;
    };
    let words = number_words(number);
    out.push(Row::value(&words, "In words"));
    let cents = match cents.len() {
        0 => 0,
        1 => cents.parse::<u64>().unwrap_or(0) * 10,
        _ => cents
            .get(..2)
            .and_then(|digits| digits.parse().ok())
            .unwrap_or(0),
    };
    let plural = if number == 1 { "" } else { "s" };
    out.push(Row::value(
        format!("{words} dollar{plural} and {cents:02}/100"),
        "As written on a check",
    ));
    let suffix = ordinal_suffix(number);
    out.push(Row::value(format!("{number}{suffix}"), "Ordinal"));
}

pub(super) fn ordinal_suffix(number: u64) -> &'static str {
    match (number % 10, number % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    }
}

fn number_words(number: u64) -> String {
    const ONES: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const TENS: [&str; 10] = [
        "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    const SCALES: [(u64, &str); 6] = [
        (1_000_000_000_000_000_000, "quintillion"),
        (1_000_000_000_000_000, "quadrillion"),
        (1_000_000_000_000, "trillion"),
        (1_000_000_000, "billion"),
        (1_000_000, "million"),
        (1_000, "thousand"),
    ];
    if number < 20 {
        return ONES[number as usize].to_owned();
    }
    if number < 100 {
        let tens = TENS[(number / 10) as usize];
        return match number % 10 {
            0 => tens.to_owned(),
            ones => format!("{tens}-{}", ONES[ones as usize]),
        };
    }
    let (value, name) = SCALES
        .into_iter()
        .find(|(value, _)| number >= *value)
        .unwrap_or((100, "hundred"));
    let head = format!("{} {name}", number_words(number / value));
    match number % value {
        0 => head,
        rest => format!("{head} {}", number_words(rest)),
    }
}

/// `px 24`, `rem 1.5` or `px 24 18` with a root size of 18.
pub(super) fn css_rows(ask: &Ask, out: &mut Vec<Row>) {
    const DEFAULT_ROOT: f64 = 16.0;
    let mut numbers = ask.text.split_whitespace().filter_map(|word| {
        word.trim_end_matches(char::is_alphabetic)
            .parse::<f64>()
            .ok()
    });
    let Some(value) = numbers.next() else {
        return;
    };
    let root = numbers
        .next()
        .filter(|root| *root > 0.0)
        .unwrap_or(DEFAULT_ROOT);
    let from_rem = ask.trigger == "rem" || ask.text.contains("rem");
    let px = if from_rem { value * root } else { value };
    let note = format!("At a {}px root", trim(root));
    let answers = [
        (format!("{}px", trim(px)), "Pixels"),
        (format!("{}rem", trim(px / root)), "Root em"),
        (format!("{}pt", trim(px * 0.75)), "Points"),
        (
            format!("{}%", trim(px / root * 100.0)),
            "Percent of the root size",
        ),
    ];
    let first = usize::from(!from_rem);
    for index in [first, 1 - first, 2, 3] {
        let (value, label) = &answers[index];
        out.push(Row::value(value, format!("{label} · {note}")));
    }
}

/// Up to four decimals, without trailing zeros.
pub(super) fn trim(value: f64) -> String {
    let text = format!("{value:.4}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".into()
    } else {
        text.to_owned()
    }
}

/// `ratio 1920x1080`, or `ratio 16:9 1280` for the matching height.
pub(super) fn ratio_rows(ask: &Ask, out: &mut Vec<Row>) {
    let numbers: Vec<u64> = ask
        .text
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .filter(|number| (1..=1_000_000).contains(number))
        .collect();
    let [width, height, rest @ ..] = numbers.as_slice() else {
        return;
    };
    let divisor = gcd(*width, *height);
    let (w, h) = (width / divisor, height / divisor);
    if let Some(new_width) = rest.first() {
        let tall = *new_width as f64 * *height as f64 / *width as f64;
        let wide = *new_width as f64 * *width as f64 / *height as f64;
        out.push(Row::value(
            format!("{new_width} × {}", tall.round()),
            format!("{new_width} wide at {w}:{h}"),
        ));
        out.push(Row::value(
            format!("{} × {new_width}", wide.round()),
            format!("{new_width} tall at {w}:{h}"),
        ));
    }
    let decimal = *width as f64 / *height as f64;
    out.push(Row::value(
        format!("{w}:{h}"),
        format!("Aspect ratio · {}:1", trim(decimal)),
    ));
    let megapixels = (*width * *height) as f64 / 1e6;
    if megapixels >= 0.1 {
        out.push(Row::value(
            format!("{megapixels:.1} MP"),
            format!("{} pixels", width * height),
        ));
        for scale in [2.0, 0.75, 0.5, 0.25] {
            out.push(Row::value(
                format!(
                    "{} × {}",
                    (*width as f64 * scale).round(),
                    (*height as f64 * scale).round()
                ),
                format!("{}% size", scale * 100.0),
            ));
        }
    }
}

pub(super) fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_prints_bases() {
        for text in ["255", "0xff", "0XFF", "0b1111_1111", "0o377"] {
            assert_eq!(parse_number(text), Some(255), "{text}");
        }
        assert_eq!(parse_number("0xzz"), None);
        assert_eq!(group_bits(10), "0b1010");
        assert_eq!(group_bits(255), "0b1111_1111");
        assert_eq!(group_bits(256), "0b0001_0000_0000");
    }

    #[test]
    fn roman_numerals_round_trip_and_reject_bad_forms() {
        for number in 1..=3999 {
            assert_eq!(from_roman(&to_roman(number).unwrap()), Some(number));
        }
        assert_eq!(to_roman(1994).as_deref(), Some("MCMXCIV"));
        for bad in ["IIII", "VX", "IC", "ABC", ""] {
            assert_eq!(from_roman(bad), None, "{bad}");
        }
        assert_eq!(to_roman(4000), None);
    }

    #[test]
    fn numbers_read_as_english() {
        assert_eq!(number_words(0), "zero");
        assert_eq!(number_words(42), "forty-two");
        assert_eq!(number_words(1_234), "one thousand two hundred thirty-four");
        assert_eq!(number_words(1_000_001), "one million one");
        assert!(number_words(u64::MAX).starts_with("eighteen quintillion"));
        for (number, suffix) in [
            (1, "st"),
            (2, "nd"),
            (3, "rd"),
            (11, "th"),
            (112, "th"),
            (23, "rd"),
        ] {
            assert_eq!(ordinal_suffix(number), suffix);
        }
    }

    #[test]
    fn small_helpers() {
        assert_eq!(trim(1.5), "1.5");
        assert_eq!(trim(24.0), "24");
        assert_eq!(trim(-0.00001), "0");
        assert_eq!(gcd(1920, 1080), 120);
    }
}
