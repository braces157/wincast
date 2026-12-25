//! Everyday money and number questions the expression calculator does not answer.

use super::convert::{gcd, trim};
use super::{Ask, Row};
use crate::inspector::format_number_commas;

/// Numbers in the text, ignoring currency signs, commas and words.
fn numbers(text: &str) -> Vec<f64> {
    text.split(|c: char| c.is_whitespace() || "/%".contains(c))
        .filter_map(|word| {
            let digits: String = word
                .chars()
                .filter(|c| c.is_ascii_digit() || matches!(c, '.' | '-'))
                .collect();
            let scale = match word.to_ascii_lowercase().chars().last() {
                Some('k') => 1e3,
                Some('m') if !word.ends_with("mo") => 1e6,
                _ => 1.0,
            };
            digits.parse::<f64>().ok().map(|number| number * scale)
        })
        .filter(|number| number.is_finite())
        .collect()
}

fn money(value: f64) -> String {
    let text = format!("{:.2}", value.abs());
    let (whole, cents) = text.split_once('.').unwrap_or((&text, "00"));
    let sign = if value < 0.0 { "-" } else { "" };
    format!("{sign}{}.{cents}", format_number_commas(whole))
}

/// `pct 45 of 60`, `pct 80 to 100`, `pct 25 off 80`.
pub(super) fn percent_rows(ask: &Ask, out: &mut Vec<Row>) {
    let [a, b, ..] = numbers(ask.text)[..] else {
        return;
    };
    let text = ask.text.to_ascii_lowercase();
    if text.contains("off") {
        let saved = b * a / 100.0;
        out.push(Row::value(
            money(b - saved),
            format!("{} with {}% off", trim(b), trim(a)),
        ));
        out.push(Row::value(money(saved), "You save"));
        return;
    }
    if text.contains("to") || text.contains("->") {
        if a != 0.0 {
            let change = (b - a) / a.abs() * 100.0;
            let word = if change < 0.0 { "decrease" } else { "increase" };
            out.push(Row::value(
                format!("{change:+.2}%"),
                format!("{word} from {} to {}", trim(a), trim(b)),
            ));
        }
        return;
    }
    if b != 0.0 {
        out.push(Row::value(
            format!("{}%", trim(a / b * 100.0)),
            format!("{} out of {}", trim(a), trim(b)),
        ));
    }
    out.push(Row::value(
        trim(b * a / 100.0),
        format!("{}% of {}", trim(a), trim(b)),
    ));
    if a != 0.0 {
        out.push(Row::value(
            format!("{:+.2}%", (b - a) / a.abs() * 100.0),
            format!("Change from {} to {}", trim(a), trim(b)),
        ));
    }
}

/// `tip 85 20% 4`: amount, percent, people. The last two are optional.
pub(super) fn tip_rows(ask: &Ask, out: &mut Vec<Row>) {
    let given = numbers(ask.text);
    let Some(bill) = given.first().copied().filter(|bill| *bill > 0.0) else {
        return;
    };
    let people = given
        .get(2)
        .copied()
        .unwrap_or(1.0)
        .round()
        .clamp(1.0, 1_000.0);
    let rates: Vec<f64> = match given.get(1) {
        Some(rate) => vec![*rate],
        None => vec![15.0, 18.0, 20.0, 25.0],
    };
    for rate in rates {
        let tip = bill * rate / 100.0;
        let total = bill + tip;
        let split = if people > 1.0 {
            format!(" · {} each for {people}", money(total / people))
        } else {
            String::new()
        };
        out.push(
            Row::value(
                money(total),
                format!("{}% tip is {}{split}", trim(rate), money(tip)),
            )
            .meta("Bill", money(bill))
            .meta("Tip", money(tip))
            .meta("Total", money(total))
            .meta("Each", money(total / people)),
        );
    }
}

/// `loan 300000 5.5% 30y`: amount, yearly rate, years.
pub(super) fn loan_rows(ask: &Ask, out: &mut Vec<Row>) {
    let [amount, rate, years, ..] = numbers(ask.text)[..] else {
        return;
    };
    if amount <= 0.0 || rate < 0.0 || !(0.0..=100.0).contains(&years) || years == 0.0 {
        return;
    }
    let payment = monthly_payment(amount, rate, years);
    let total = payment * years * 12.0;
    out.push(
        Row::value(money(payment), "Monthly payment")
            .meta("Amount", money(amount))
            .meta("Rate", format!("{}% a year", trim(rate)))
            .meta("Term", format!("{} years", trim(years)))
            .meta("Interest", money(total - amount))
            .meta("Total paid", money(total)),
    );
    out.push(Row::value(money(total - amount), "Total interest"));
    out.push(Row::value(money(total), "Total paid"));
}

fn monthly_payment(amount: f64, yearly_rate: f64, years: f64) -> f64 {
    let months = years * 12.0;
    let rate = yearly_rate / 1200.0;
    if rate == 0.0 {
        return amount / months;
    }
    amount * rate / (1.0 - (1.0 + rate).powf(-months))
}

/// `invest 1000 7% 10y 100`: start, yearly growth, years, monthly deposit.
pub(super) fn invest_rows(ask: &Ask, out: &mut Vec<Row>) {
    let given = numbers(ask.text);
    let [start, rate, years, ..] = given[..] else {
        return;
    };
    if !(0.0..=100.0).contains(&years) || !(-100.0..=1000.0).contains(&rate) {
        return;
    }
    let deposit = given.get(3).copied().unwrap_or(0.0);
    let months = (years * 12.0).round();
    let growth = 1.0 + rate / 1200.0;
    let factor = growth.powf(months);
    let deposits = if rate == 0.0 {
        deposit * months
    } else {
        deposit * (factor - 1.0) / (growth - 1.0)
    };
    let value = start * factor + deposits;
    let paid_in = start + deposit * months;
    out.push(
        Row::value(money(value), format!("After {} years", trim(years)))
            .meta("Start", money(start))
            .meta("Monthly", money(deposit))
            .meta("Growth", format!("{}% a year", trim(rate)))
            .meta("Paid in", money(paid_in))
            .meta("Gain", money(value - paid_in)),
    );
    out.push(Row::value(money(value - paid_in), "Gain"));
}

/// `stats 3 1 4 1 5`
pub(super) fn stats_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let mut values: Vec<f64> = text
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';'))
        .filter_map(|word| word.parse().ok())
        .filter(|value: &f64| value.is_finite())
        .collect();
    if values.len() < 2 {
        return;
    }
    values.sort_by(f64::total_cmp);
    let count = values.len();
    let sum: f64 = values.iter().sum();
    let mean = sum / count as f64;
    let median = (values[(count - 1) / 2] + values[count / 2]) / 2.0;
    let squares: f64 = values.iter().map(|value| (value - mean).powi(2)).sum();
    let deviation = (squares / (count - 1) as f64).sqrt();
    for (value, label) in [
        (sum, "Sum"),
        (mean, "Average"),
        (median, "Median"),
        (values[0], "Smallest"),
        (values[count - 1], "Largest"),
        (values[count - 1] - values[0], "Range"),
        (deviation, "Standard deviation (sample)"),
    ] {
        out.push(Row::value(
            trim(value),
            format!("{label} of {count} numbers"),
        ));
    }
}

/// `factor 360`, or `factor 12 18` for the common divisor and multiple.
pub(super) fn factor_rows(ask: &Ask, out: &mut Vec<Row>) {
    const LARGEST: u64 = 1_000_000_000_000;
    let values: Vec<u64> = ask
        .text
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter_map(|word| word.parse().ok())
        .filter(|value| (1..=LARGEST).contains(value))
        .collect();
    if values.len() > 1 {
        let divisor = values.iter().copied().fold(0, gcd);
        let multiple = values.iter().try_fold(1u64, |lcm, value| {
            (lcm / gcd(lcm, *value)).checked_mul(*value)
        });
        out.push(Row::value(divisor.to_string(), "Greatest common divisor"));
        if let Some(multiple) = multiple {
            out.push(Row::value(multiple.to_string(), "Least common multiple"));
        }
    }
    let Some(&number) = values.first() else {
        return;
    };
    let factors = prime_factors(number);
    if factors.len() == 1 && factors[0].1 == 1 {
        out.push(Row::value(number.to_string(), "Is a prime number"));
        return;
    }
    let product: Vec<String> = factors
        .iter()
        .map(|(prime, power)| match power {
            1 => prime.to_string(),
            _ => format!("{prime}^{power}"),
        })
        .collect();
    if !product.is_empty() {
        out.push(Row::value(
            product.join(" × "),
            format!("Prime factors of {number}"),
        ));
        let count: u32 = factors.iter().map(|(_, power)| power + 1).product();
        out.push(Row::value(
            count.to_string(),
            format!("Divisors of {number}"),
        ));
    }
}

fn prime_factors(mut number: u64) -> Vec<(u64, u32)> {
    let mut factors = Vec::new();
    let mut candidate = 2;
    while candidate * candidate <= number {
        let mut power = 0;
        while number.is_multiple_of(candidate) {
            number /= candidate;
            power += 1;
        }
        if power > 0 {
            factors.push((candidate, power));
        }
        candidate += if candidate == 2 { 1 } else { 2 };
    }
    if number > 1 {
        factors.push((number, 1));
    }
    factors
}

/// `download 50gb 100mbps`
pub(super) fn download_rows(ask: &Ask, out: &mut Vec<Row>) {
    let text = ask.text.to_ascii_lowercase();
    let mut size = None;
    let mut speed = None;
    let words: Vec<&str> = text
        .split_whitespace()
        .filter(|word| *word != "at")
        .collect();
    let mut index = 0;
    while index < words.len() {
        let split = words[index]
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(words[index].len());
        let (digits, mut unit) = words[index].split_at(split);
        if unit.is_empty() && index + 1 < words.len() {
            index += 1;
            unit = words[index];
        }
        index += 1;
        let Ok(number) = digits.parse::<f64>() else {
            continue;
        };
        if let Some(bits) = speed_bits(unit) {
            speed = Some(number * bits);
        } else if let Some(bytes) = size_bytes(unit) {
            size = Some(number * bytes);
        }
    }
    let Some(bytes) = size.filter(|bytes| *bytes > 0.0) else {
        return;
    };
    let speeds = match speed.filter(|speed| *speed > 0.0) {
        Some(speed) => vec![speed],
        None => vec![25e6, 100e6, 500e6, 1e9],
    };
    for bits in speeds {
        let seconds = (bytes * 8.0 / bits).ceil().min(1e15) as i64;
        out.push(Row::value(
            super::datetime::duration_text(seconds),
            format!("At {} Mbps ({} MB/s)", trim(bits / 1e6), trim(bits / 8e6)),
        ));
    }
}

fn size_bytes(unit: &str) -> Option<f64> {
    Some(match unit {
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" | "g" => 1e9,
        "tb" | "t" => 1e12,
        "kib" => 1024.0,
        "mib" => 1048576.0,
        "gib" => 1073741824.0,
        "tib" => 1099511627776.0,
        _ => return None,
    })
}

fn speed_bits(unit: &str) -> Option<f64> {
    Some(match unit {
        "kbps" | "kbit" => 1e3,
        "mbps" | "mbit" | "mbit/s" => 1e6,
        "gbps" | "gbit" | "gbit/s" => 1e9,
        "kb/s" => 8e3,
        "mb/s" => 8e6,
        "gb/s" => 8e9,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_amounts_people_write() {
        assert_eq!(numbers("$1,250.50 20% 4"), [1250.5, 20.0, 4.0]);
        assert_eq!(numbers("loan 300k at 5.5% for 30y"), [300_000.0, 5.5, 30.0]);
        assert_eq!(numbers("45 of 60"), [45.0, 60.0]);
    }

    #[test]
    fn money_has_two_decimals_and_groups() {
        assert_eq!(money(1234567.891), "1,234,567.89");
        assert_eq!(money(-3.5), "-3.50");
        assert_eq!(money(0.005), "0.01");
    }

    #[test]
    fn loan_matches_the_standard_annuity_formula() {
        assert_eq!(money(monthly_payment(300_000.0, 5.5, 30.0)), "1,703.37");
        assert_eq!(money(monthly_payment(12_000.0, 0.0, 1.0)), "1,000.00");
    }

    #[test]
    fn factors_and_primes() {
        assert_eq!(prime_factors(360), [(2, 3), (3, 2), (5, 1)]);
        assert_eq!(prime_factors(97), [(97, 1)]);
        assert!(prime_factors(1).is_empty());
        assert_eq!(prime_factors(999_999_999_989), [(999_999_999_989, 1)]);
    }
}
