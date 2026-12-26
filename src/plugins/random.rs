//! Dice, coins, picks and random identifiers, all from the Windows random generator.

use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};

use super::{Ask, Row};
use std::time::{SystemTime, UNIX_EPOCH};

/// The BIP-39 English list: 2048 short, distinct words, so each adds 11 bits.
const WORDS: &str = include_str!("data/words.txt");
const WORD_BITS: f64 = 11.0;

fn random_u64() -> Option<u64> {
    let mut bytes = [0u8; 8];
    // SAFETY: A null algorithm is allowed with this flag, and the slice carries its length.
    unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .is_ok()
        .then(|| u64::from_le_bytes(bytes))
}

/// A uniform number below `limit`, rejecting the tail that would favor small values.
fn below(limit: u64) -> Option<u64> {
    if limit <= 1 {
        return Some(0);
    }
    let fair = u64::MAX - u64::MAX % limit;
    loop {
        let value = random_u64()?;
        if value < fair {
            return Some(value % limit);
        }
    }
}

struct Dice {
    count: u64,
    sides: u64,
    bonus: i64,
}

/// `d20`, `2d6`, `3d8+4`
fn parse_dice(text: &str) -> Option<Dice> {
    let text = text.trim().to_ascii_lowercase().replace(' ', "");
    let (count, rest) = text.split_once('d')?;
    let count = if count.is_empty() {
        1
    } else {
        count.parse().ok()?
    };
    let split = rest.find(['+', '-']).unwrap_or(rest.len());
    let (sides, bonus) = rest.split_at(split);
    let sides = sides.parse().ok()?;
    let bonus = if bonus.is_empty() {
        0
    } else {
        bonus.parse().ok()?
    };
    ((1..=100).contains(&count) && (2..=1_000_000).contains(&sides)).then_some(Dice {
        count,
        sides,
        bonus,
    })
}

fn push_roll(dice: &Dice, out: &mut Vec<Row>) {
    let Some(rolls) = (0..dice.count)
        .map(|_| Some(1 + below(dice.sides)?))
        .collect::<Option<Vec<_>>>()
    else {
        return;
    };
    let total = i128::from(rolls.iter().sum::<u64>()) + i128::from(dice.bonus);
    let list = rolls
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(" + ");
    let bonus = match dice.bonus {
        0 => String::new(),
        bonus => format!(" {bonus:+}"),
    };
    let detail = format!("{}d{}: {list}{bonus}", dice.count, dice.sides);
    out.push(reroll(Row::value(total.to_string(), detail)));
}

fn reroll(row: Row) -> Row {
    row.action("again", "Try Again", "Ctrl+R")
}

pub(super) fn run_again(run: &super::Run) -> anyhow::Result<crate::core::types::ExecOutcome> {
    match run.action {
        "again" => Ok(crate::core::types::ExecOutcome::RefreshResults),
        other => anyhow::bail!("Unknown action {other}"),
    }
}

pub(super) fn dice_rows(ask: &Ask, out: &mut Vec<Row>) {
    if ask.text.is_empty() {
        for sides in [6, 20, 100] {
            push_roll(
                &Dice {
                    count: 1,
                    sides,
                    bonus: 0,
                },
                out,
            );
        }
        push_roll(
            &Dice {
                count: 2,
                sides: 6,
                bonus: 0,
            },
            out,
        );
        return;
    }
    let dice = parse_dice(ask.text).or_else(|| {
        let sides = ask
            .text
            .parse()
            .ok()
            .filter(|sides| (2..=1_000_000).contains(sides))?;
        Some(Dice {
            count: 1,
            sides,
            bonus: 0,
        })
    });
    if let Some(dice) = dice {
        push_roll(&dice, out);
    }
}

/// Recognizes `2d6` without a trigger word.
pub(super) fn dice_root(ask: &Ask, out: &mut Vec<Row>) {
    let looks_like_dice = ask.text.len() <= 12
        && ask.text.contains(['d', 'D'])
        && ask.text.bytes().any(|b| b.is_ascii_digit())
        && ask
            .text
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'd' | b'D' | b'+' | b'-' | b' '));
    if looks_like_dice && let Some(dice) = parse_dice(ask.text) {
        push_roll(&dice, out);
    }
}

pub(super) fn coin_rows(ask: &Ask, out: &mut Vec<Row>) {
    let count = ask.text.parse::<u64>().unwrap_or(1).clamp(1, 1_000);
    let Some(heads) = (0..count).try_fold(0, |heads, _| Some(heads + below(2)?)) else {
        return;
    };
    let row = if count == 1 {
        Row::value(if heads == 1 { "Heads" } else { "Tails" }, "Coin flip")
    } else {
        Row::value(
            format!("{heads} heads, {} tails", count - heads),
            format!("{count} coin flips"),
        )
    };
    out.push(reroll(row));
}

pub(super) fn pick_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let separator: &[char] = if text.contains('\n') {
        &['\n']
    } else if text.contains(',') {
        &[',']
    } else {
        &[' ']
    };
    let mut items: Vec<&str> = text
        .split(separator)
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .collect();
    if items.len() < 2 {
        return;
    }
    // Fisher-Yates; the first item of the shuffled list is the pick.
    for index in (1..items.len()).rev() {
        let Some(pick) = below(index as u64 + 1) else {
            return;
        };
        items.swap(index, pick as usize);
    }
    out.push(reroll(Row::value(
        items[0],
        format!("Picked from {} choices", items.len()),
    )));
    out.push(Row::copy(
        "Shuffled Order",
        items.join(", "),
        items.join("\n"),
    ));
}

pub(super) fn number_rows(ask: &Ask, out: &mut Vec<Row>) {
    let given: Vec<i64> = ask
        .text
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter_map(|word| word.parse().ok())
        .collect();
    let (low, high) = match given[..] {
        [] => (1, 100),
        [high] => (1, high),
        [low, high, ..] => (low, high),
    };
    let (low, high) = (low.min(high), low.max(high));
    let Some(span) = high.checked_sub(low).and_then(|span| span.checked_add(1)) else {
        return;
    };
    let draw = || Some(low + below(span as u64)? as i64);
    let Some(number) = draw() else { return };
    out.push(reroll(Row::value(
        number.to_string(),
        format!("Random number from {low} to {high}"),
    )));
    let Some(five) = (0..5)
        .map(|_| Some(draw()?.to_string()))
        .collect::<Option<Vec<_>>>()
    else {
        return;
    };
    out.push(Row::value(five.join(", "), "Five random numbers"));
}

pub(super) fn passphrase_rows(ask: &Ask, out: &mut Vec<Row>) {
    let count = ask.text.parse::<usize>().unwrap_or(5).clamp(3, 12);
    let words: Vec<&str> = WORDS.lines().collect();
    let phrase = || -> Option<Vec<&str>> {
        (0..count)
            .map(|_| Some(words[below(words.len() as u64)? as usize]))
            .collect()
    };
    let (Some(first), Some(second), Some(third), Some(number)) =
        (phrase(), phrase(), phrase(), below(90))
    else {
        return;
    };
    let bits = count as f64 * WORD_BITS;
    out.push(reroll(
        Row::value(first.join("-"), format!("{count} words, {bits:.0} bits")).secret(),
    ));
    let capital: Vec<String> = second
        .iter()
        .map(|word| format!("{}{}", word[..1].to_uppercase(), &word[1..]))
        .collect();
    out.push(
        Row::value(
            format!("{}{}", capital.join("-"), number + 10),
            "With capitals and a number, for sites that demand them",
        )
        .secret(),
    );
    out.push(Row::value(third.join(" "), "With spaces").secret());
}

pub(super) fn pin_rows(ask: &Ask, out: &mut Vec<Row>) {
    let length = ask.text.parse::<usize>().unwrap_or(6).clamp(3, 32);
    let Some(pin) = from_alphabet(b"0123456789", length) else {
        return;
    };
    out.push(reroll(
        Row::value(pin, format!("Random {length}-digit PIN")).secret(),
    ));
}

pub(super) fn id_rows(_: &Ask, out: &mut Vec<Row>) {
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return;
    };
    let millis = now.as_millis() as u64;
    let (Some(uuid), Some(ulid)) = (uuid_v7(millis), ulid(millis)) else {
        return;
    };
    out.push(reroll(Row::value(uuid, "UUID v7, sorts by time")));
    out.push(Row::value(
        crate::providers::utilities::generate_uuid_v4(),
        "UUID v4, fully random",
    ));
    out.push(Row::value(ulid, "ULID, sorts by time"));
    if let Some(value) = from_alphabet(NANOID, 21) {
        out.push(Row::value(value, "Nano ID"));
    }
    for (length, label) in [
        (32, "32 hex digits, 128 bits"),
        (64, "64 hex digits, 256-bit secret"),
    ] {
        if let Some(value) = from_alphabet(b"0123456789abcdef", length) {
            out.push(Row::value(value, label).secret());
        }
    }
    if let Some(value) = from_alphabet(LOWER, 8) {
        out.push(Row::value(value, "Short id"));
    }
}

const NANOID: &[u8] = b"useandom-26T198340PX75pxJACKVERYMINDBUSHWOLF_GQZbfghjklqvwyzrict";
const LOWER: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";

fn from_alphabet(alphabet: &[u8], length: usize) -> Option<String> {
    (0..length)
        .map(|_| Some(alphabet[below(alphabet.len() as u64)? as usize] as char))
        .collect()
}

fn uuid_v7(millis: u64) -> Option<String> {
    let random = u128::from(random_u64()?) << 64 | u128::from(random_u64()?);
    let time = u128::from(millis & 0xffff_ffff_ffff) << 80;
    let fields = random & 0x0000_0000_0000_0fff_3fff_ffff_ffff_ffff;
    let hex = format!("{:032x}", time | 0x7 << 76 | 0x8 << 60 | fields);
    Some(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

fn ulid(millis: u64) -> Option<String> {
    const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let random = u128::from(random_u64()?) << 16 | u128::from(random_u64()? & 0xffff);
    let value = u128::from(millis & 0xffff_ffff_ffff) << 80 | random;
    Some(
        (0..26)
            .rev()
            .map(|digit| CROCKFORD[(value >> (digit * 5)) as usize & 31] as char)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_numbers_stay_in_range_and_vary() {
        let draws: std::collections::HashSet<u64> = (0..500).map(|_| below(10).unwrap()).collect();
        assert_eq!(draws.len(), 10);
        assert!(draws.iter().all(|value| *value < 10));
        assert_eq!(below(1), Some(0));
        assert_eq!(below(0), Some(0));
    }

    #[test]
    fn dice_notation_is_parsed_strictly() {
        let dice = parse_dice("3d8+4").unwrap();
        assert_eq!((dice.count, dice.sides, dice.bonus), (3, 8, 4));
        assert_eq!(parse_dice("d20").unwrap().count, 1);
        assert_eq!(parse_dice("2d6-1").unwrap().bonus, -1);
        for bad in ["d", "0d6", "2d1", "200d6", "ad6", "d6x", "2d6++"] {
            assert!(parse_dice(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn word_list_is_complete_and_plain() {
        let words: Vec<&str> = WORDS.lines().collect();
        assert_eq!(words.len(), 1 << WORD_BITS as u32);
        assert!(
            words
                .iter()
                .all(|w| w.bytes().all(|b| b.is_ascii_lowercase()))
        );
        let unique: std::collections::HashSet<_> = words.iter().collect();
        assert_eq!(unique.len(), words.len());
    }

    #[test]
    fn identifiers_have_their_documented_shape() {
        let uuid = uuid_v7(0x0123_4567_89ab).unwrap();
        assert!(uuid.starts_with("01234567-89ab-7"));
        assert!(matches!(uuid.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
        assert_eq!(uuid.len(), 36);
        // The time part of a ULID is its first ten digits.
        let id = ulid(1_469_918_176_385).unwrap();
        assert_eq!((&id[..10], id.len()), ("01ARYZ6S41", 26));
        assert_eq!(
            NANOID
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            64
        );
        assert_eq!(from_alphabet(NANOID, 21).unwrap().len(), 21);
    }
}
