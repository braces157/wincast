//! Tools that rewrite or measure text, from the search box or the clipboard.

use std::collections::HashSet;

use super::{Ask, Row};

pub(super) fn case_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let words = split_words(&text);
    if words.is_empty() {
        return;
    }
    let lower: Vec<String> = words.iter().map(|word| word.to_lowercase()).collect();
    let capital: Vec<String> = lower.iter().map(|word| capitalize(word)).collect();
    let camel = format!("{}{}", lower[0], capital[1..].concat());
    for (value, label) in [
        (camel, "camelCase"),
        (capital.concat(), "PascalCase"),
        (lower.join("_"), "snake_case"),
        (lower.join("-"), "kebab-case, URL slug"),
        (lower.join("_").to_uppercase(), "CONSTANT_CASE"),
        (title_case(&text), "Title Case"),
        (sentence_case(&text), "Sentence case"),
        (text.to_uppercase(), "UPPER CASE"),
        (text.to_lowercase(), "lower case"),
        (lower.join("."), "dot.case"),
        (lower.join("/"), "path/case"),
    ] {
        out.push(Row::value(value, label));
    }
}

pub(super) fn count_rows(ask: &Ask, out: &mut Vec<Row>) {
    const READING_WORDS_PER_MINUTE: usize = 230;
    const SPEAKING_WORDS_PER_MINUTE: usize = 140;
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let words = text.split_whitespace().count();
    let characters = text.chars().count();
    let without_spaces = text.chars().filter(|c| !c.is_whitespace()).count();
    let lines = text.lines().count();
    let sentences = text
        .split(['.', '!', '?', '。'])
        .filter(|part| part.chars().any(char::is_alphanumeric))
        .count();
    let paragraphs = text
        .split("\n\n")
        .filter(|part| !part.trim().is_empty())
        .count();
    let minutes = |rate: usize| match (words * 60).div_ceil(rate) {
        seconds @ 0..60 => format!("{seconds} sec"),
        seconds => format!("{} min {} sec", seconds / 60, seconds % 60),
    };
    let summary = format!("{words} words, {characters} characters, {lines} lines");
    out.push(
        Row::copy(&summary, "Text statistics", &summary)
            .text(super::row::one_line(&text))
            .meta("Words", words.to_string())
            .meta("Characters", characters.to_string())
            .meta("No spaces", without_spaces.to_string())
            .meta("Bytes", text.len().to_string())
            .meta("Sentences", sentences.to_string())
            .meta("Paragraphs", paragraphs.to_string())
            .meta("Reading", minutes(READING_WORDS_PER_MINUTE))
            .meta("Speaking", minutes(SPEAKING_WORDS_PER_MINUTE)),
    );
}

pub(super) fn lines_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() < 2 {
        out.push(Row::hint(
            "Copy several lines first",
            "Then sort, dedupe, trim, number or join them",
            "lines",
        ));
        return;
    }
    let join = |lines: Vec<&str>| lines.join("\n");
    let mut sorted = lines.clone();
    sorted.sort_by_key(|line| line.to_lowercase());
    let mut descending = sorted.clone();
    descending.reverse();
    let mut seen = HashSet::new();
    let unique: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| seen.insert(*line))
        .collect();
    let removed = lines.len() - unique.len();
    let reversed: Vec<&str> = lines.iter().rev().copied().collect();
    let trimmed: Vec<&str> = lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect();
    let numbered: Vec<String> = (1..)
        .zip(&lines)
        .map(|(number, line)| format!("{number}. {line}"))
        .collect();
    let quoted: Vec<String> = trimmed.iter().map(|line| format!("'{line}'")).collect();
    let count = lines.len();
    for (title, note, value) in [
        ("Sort A to Z", format!("{count} lines"), join(sorted)),
        ("Sort Z to A", format!("{count} lines"), join(descending)),
        (
            "Remove Duplicates",
            format!("{removed} repeated lines"),
            join(unique),
        ),
        ("Reverse Order", format!("{count} lines"), join(reversed)),
        (
            "Trim and Drop Blank Lines",
            format!("{} lines left", trimmed.len()),
            trimmed.join("\n"),
        ),
        ("Number Lines", "1. 2. 3.".into(), numbered.join("\n")),
        ("Join with Commas", "One line".into(), trimmed.join(", ")),
        (
            "Join as Quoted List",
            "For SQL IN (...)".into(),
            quoted.join(", "),
        ),
        ("Join with Spaces", "One line".into(), trimmed.join(" ")),
    ] {
        out.push(Row::copy(title, note, &value).code(&value));
    }
}

pub(super) fn extract_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let tokens = || {
        text.split(|c: char| c.is_whitespace() || "<>\"'(),;[]{}|`".contains(c))
            .map(|token| token.trim_matches(|c: char| ".:!?".contains(c)))
            .filter(|token| !token.is_empty())
    };
    let emails = unique(tokens().filter(|token| is_email(token)));
    let links = unique(tokens().filter(|token| {
        token.starts_with("http://") || token.starts_with("https://") || token.starts_with("www.")
    }));
    let addresses = unique(tokens().filter(|token| token.parse::<std::net::IpAddr>().is_ok()));
    let numbers = unique(tokens().filter(|token| {
        token.bytes().any(|b| b.is_ascii_digit()) && token.replace(',', "").parse::<f64>().is_ok()
    }));
    let hashtags = unique(tokens().filter(|token| {
        token.len() > 1 && token.starts_with(['#', '@']) && !token[1..].contains(['#', '@'])
    }));
    for (title, found) in [
        ("Email Addresses", emails),
        ("Links", links),
        ("IP Addresses", addresses),
        ("Numbers", numbers),
        ("Hashtags and Mentions", hashtags),
    ] {
        if !found.is_empty() {
            let value = found.join("\n");
            out.push(Row::copy(title, format!("{} found", found.len()), &value).code(&value));
        }
    }
    if out.is_empty() {
        out.push(Row::hint(
            "Nothing to extract",
            "Copy text that has emails, links, numbers or IP addresses",
            "extract",
        ));
    }
}

fn unique<'a>(items: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    items.filter(|item| seen.insert(*item)).collect()
}

fn is_email(token: &str) -> bool {
    let Some((name, domain)) = token.split_once('@') else {
        return false;
    };
    let word = |c: char| c.is_alphanumeric() || "._%+-".contains(c);
    !name.is_empty()
        && name.chars().all(word)
        && domain.chars().all(word)
        && domain
            .rsplit_once('.')
            .is_some_and(|(host, top)| !host.is_empty() && top.len() >= 2)
}

pub(super) fn plain_rows(_: &Ask, out: &mut Vec<Row>) {
    let Some(text) = crate::platform::paste::read_clipboard_text() else {
        out.push(Row::hint(
            "The clipboard has no text",
            "Copy something first",
            "plain",
        ));
        return;
    };
    let single = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let straight = straighten(&text);
    out.push(
        Row::call(
            "Paste as Plain Text",
            "Without fonts, colors or links",
            "paste",
            "Paste into Active App",
            &text,
        )
        .text(&text)
        .action("copy", "Copy as Plain Text", "Ctrl+Shift+C"),
    );
    out.push(Row::copy(
        "On One Line",
        "Line breaks become spaces",
        &single,
    ));
    if straight != text {
        out.push(Row::copy(
            "With Straight Quotes",
            "Replaces curly quotes and long dashes",
            &straight,
        ));
    }
}

fn straighten(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '‘' | '’' => '\'',
            '“' | '”' => '"',
            '–' | '—' => '-',
            '\u{a0}' => ' ',
            other => other,
        })
        .collect::<String>()
        .replace('…', "...")
}

/// Compares the two texts that were copied last.
pub(super) fn diff_rows(ask: &Ask, out: &mut Vec<Row>) {
    let mut clips = super::lock(ask.storage)
        .list_clipboard(60)
        .unwrap_or_default();
    clips.retain(|clip| clip.text_content.is_some());
    clips.sort_by_key(|clip| std::cmp::Reverse(clip.last_copied_at));
    let mut texts = clips.into_iter().filter_map(|clip| clip.text_content);
    let (Some(new), Some(old)) = (texts.next(), texts.next()) else {
        out.push(Row::hint(
            "Copy two texts first",
            "The newest is compared with the one before it",
            "diff",
        ));
        return;
    };
    match diff_lines(&old, &new) {
        Some((_, 0, 0)) => out.push(Row::hint("Both texts are the same", "Line by line", "diff")),
        Some((report, added, removed)) => out.push(
            Row::copy(
                format!("{added} lines added, {removed} removed"),
                "Last copied text compared with the one before",
                &report,
            )
            .code(&report),
        ),
        None => out.push(Row::hint(
            "Too long to compare",
            "The limit is 2,000 changed lines on each side",
            "diff",
        )),
    }
}

/// A line diff with unchanged runs left out, and the counts of added and removed lines.
fn diff_lines(old: &str, new: &str) -> Option<(String, usize, usize)> {
    const MAX_LINES: usize = 2_000;
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    // Shared lines at both ends need no table, which keeps typical edits small.
    let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let end = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (a, b) = (&old[start..old.len() - end], &new[start..new.len() - end]);
    if a.len() > MAX_LINES || b.len() > MAX_LINES {
        return None;
    }
    // Longest common subsequence of a[i..] and b[j..], one row per line of `a`.
    let width = b.len() + 1;
    let mut table = vec![0u16; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            table[i * width + j] = if a[i] == b[j] {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j, mut added, mut removed) = (0, 0, 0, 0);
    let mut report = Vec::new();
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            report.push(format!("  {}", a[i]));
            i += 1;
            j += 1;
        } else if j == b.len()
            || (i < a.len() && table[(i + 1) * width + j] >= table[i * width + j + 1])
        {
            report.push(format!("- {}", a[i]));
            removed += 1;
            i += 1;
        } else {
            report.push(format!("+ {}", b[j]));
            added += 1;
            j += 1;
        }
    }
    Some((report.join("\n"), added, removed))
}

/// `replace old with new` or `replace old => new`, applied to the clipboard.
pub(super) fn replace_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some((old, new)) = ["=>", " with "]
        .iter()
        .find_map(|mark| ask.text.split_once(mark))
        .map(|(old, new)| (old.trim(), new.trim()))
        .filter(|(old, _)| !old.is_empty())
    else {
        return;
    };
    let Some(clip) = crate::platform::paste::read_clipboard_text() else {
        out.push(Row::hint(
            "The clipboard has no text",
            "Copy the text to change first",
            "replace ",
        ));
        return;
    };
    let Some(count) = replacement_count(&clip, old, new) else {
        out.push(Row::hint(
            "The clipboard text or replacement is too large",
            "Keep both the input and result within 256 KiB",
            "replace ",
        ));
        return;
    };
    if count == 0 {
        out.push(Row::hint(
            format!("The clipboard does not contain “{old}”"),
            "The search is case-sensitive",
            "replace ",
        ));
        return;
    }
    out.push(Row::copy(
        format!("Replace {count} × “{old}” with “{new}”"),
        "In the clipboard text",
        clip.replace(old, new),
    ));
}

/// Check expansion before allocating the result on each keystroke.
fn replacement_count(clip: &str, old: &str, new: &str) -> Option<usize> {
    if clip.len() > super::MAX_INPUT_BYTES {
        return None;
    }
    let count = clip.matches(old).count();
    let growth = new.len().saturating_sub(old.len()).checked_mul(count)?;
    (growth <= super::MAX_INPUT_BYTES - clip.len()).then_some(count)
}

pub(super) fn lorem_rows(ask: &Ask, out: &mut Vec<Row>) {
    let count = ask
        .text
        .split_whitespace()
        .find_map(|word| word.parse::<usize>().ok())
        .unwrap_or(3)
        .clamp(1, 50);
    let words_wanted = ask.text.contains("word");
    if words_wanted {
        let words = lorem_words(count);
        out.push(Row::copy(format!("{count} words"), "Lorem ipsum", words));
        return;
    }
    let plural = if count == 1 { "" } else { "s" };
    let paragraphs: Vec<String> = (0..count).map(lorem_paragraph).collect();
    out.push(Row::copy(
        format!("{count} paragraph{plural}"),
        "Lorem ipsum",
        paragraphs.join("\n\n"),
    ));
    out.push(Row::copy(
        format!("{count} paragraph{plural} in HTML"),
        "Wrapped in <p> tags",
        paragraphs
            .iter()
            .map(|text| format!("<p>{text}</p>"))
            .collect::<Vec<_>>()
            .join("\n"),
    ));
    out.push(Row::copy(
        format!("{} words", count * 10),
        "One run of text",
        lorem_words(count * 10),
    ));
}

const LOREM: &str = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor incididunt ut labore et dolore magna aliqua ut enim ad minim veniam quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea commodo consequat duis aute irure dolor in reprehenderit in voluptate velit esse cillum dolore eu fugiat nulla pariatur excepteur sint occaecat cupidatat non proident sunt in culpa qui officia deserunt mollit anim id est laborum";

fn lorem_words(count: usize) -> String {
    let words: Vec<&str> = LOREM.split(' ').cycle().take(count).collect();
    capitalize(&words.join(" "))
}

fn lorem_paragraph(index: usize) -> String {
    const SENTENCES: [usize; 5] = [8, 11, 14, 9, 12];
    let mut words = LOREM.split(' ').cycle().skip(index * 17 % 69);
    SENTENCES
        .iter()
        .map(|length| {
            let sentence: Vec<&str> = words.by_ref().take(*length).collect();
            format!("{}.", capitalize(&sentence.join(" ")))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn fancy_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    // First code points of the uppercase, lowercase and digit runs of each Unicode style.
    const STYLES: [(&str, u32, u32, u32); 8] = [
        ("Bold", 0x1D400, 0x1D41A, 0x1D7CE),
        ("Bold sans", 0x1D5D4, 0x1D5EE, 0x1D7EC),
        ("Italic sans", 0x1D608, 0x1D622, 0),
        ("Bold script", 0x1D4D0, 0x1D4EA, 0),
        ("Bold gothic", 0x1D56C, 0x1D586, 0),
        ("Double-struck", 0x1D538, 0x1D552, 0x1D7D8),
        ("Monospace", 0x1D670, 0x1D68A, 0x1D7F6),
        ("Full width", 0xFF21, 0xFF41, 0xFF10),
    ];
    for (name, upper, lower, digit) in STYLES {
        let styled: String = text
            .chars()
            .map(|c| styled_char(c, upper, lower, digit))
            .collect();
        out.push(Row::value(styled, name));
    }
    out.push(Row::value(small_caps(&text), "Small caps"));
    out.push(Row::value(upside_down(&text), "Upside down"));
    for (mark, name) in [('\u{336}', "Struck through"), ('\u{332}', "Underlined")] {
        let marked: String = text.chars().flat_map(|c| [c, mark]).collect();
        out.push(Row::value(marked, name));
    }
    out.push(Row::value(
        text.chars().rev().collect::<String>(),
        "Reversed",
    ));
}

fn styled_char(c: char, upper: u32, lower: u32, digit: u32) -> char {
    let offset = |base: u32, first: char| char::from_u32(base + (c as u32 - first as u32));
    let styled = match c {
        'A'..='Z' => offset(upper, 'A'),
        'a'..='z' => offset(lower, 'a'),
        '0'..='9' if digit != 0 => offset(digit, '0'),
        _ => None,
    };
    // Unicode placed some double-struck capitals in an older block and left holes behind.
    let hole = upper == 0x1D538;
    match c {
        'C' if hole => 'ℂ',
        'H' if hole => 'ℍ',
        'N' if hole => 'ℕ',
        'P' if hole => 'ℙ',
        'Q' if hole => 'ℚ',
        'R' if hole => 'ℝ',
        'Z' if hole => 'ℤ',
        _ => styled.unwrap_or(c),
    }
}

fn small_caps(text: &str) -> String {
    const CAPS: [char; 26] = [
        'ᴀ', 'ʙ', 'ᴄ', 'ᴅ', 'ᴇ', 'ꜰ', 'ɢ', 'ʜ', 'ɪ', 'ᴊ', 'ᴋ', 'ʟ', 'ᴍ', 'ɴ', 'ᴏ', 'ᴘ', 'ǫ', 'ʀ',
        's', 'ᴛ', 'ᴜ', 'ᴠ', 'ᴡ', 'x', 'ʏ', 'ᴢ',
    ];
    text.chars()
        .map(|c| match c {
            'a'..='z' => CAPS[c as usize - 'a' as usize],
            _ => c,
        })
        .collect()
}

fn upside_down(text: &str) -> String {
    const FROM: &str = "abcdefghijklmnopqrstuvwxyz1234567890.,!?'\"()[]{}<>&_";
    const TO: &str = "ɐqɔpǝɟƃɥᴉɾʞlɯuodbɹsʇnʌʍxʎzƖᄅƐㄣϛ9ㄥ860˙'¡¿,„)(][}{><⅋‾";
    text.to_lowercase()
        .chars()
        .rev()
        .map(|c| {
            FROM.chars()
                .position(|from| from == c)
                .and_then(|index| TO.chars().nth(index))
                .unwrap_or(c)
        })
        .collect()
}

const MORSE: [(char, &str); 46] = [
    ('a', ".-"),
    ('b', "-..."),
    ('c', "-.-."),
    ('d', "-.."),
    ('e', "."),
    ('f', "..-."),
    ('g', "--."),
    ('h', "...."),
    ('i', ".."),
    ('j', ".---"),
    ('k', "-.-"),
    ('l', ".-.."),
    ('m', "--"),
    ('n', "-."),
    ('o', "---"),
    ('p', ".--."),
    ('q', "--.-"),
    ('r', ".-."),
    ('s', "..."),
    ('t', "-"),
    ('u', "..-"),
    ('v', "...-"),
    ('w', ".--"),
    ('x', "-..-"),
    ('y', "-.--"),
    ('z', "--.."),
    ('1', ".----"),
    ('2', "..---"),
    ('3', "...--"),
    ('4', "....-"),
    ('5', "....."),
    ('6', "-...."),
    ('7', "--..."),
    ('8', "---.."),
    ('9', "----."),
    ('0', "-----"),
    ('.', ".-.-.-"),
    (',', "--..--"),
    ('?', "..--.."),
    ('!', "-.-.--"),
    ('/', "-..-."),
    ('@', ".--.-."),
    ('-', "-....-"),
    (':', "---..."),
    ('=', "-...-"),
    ('+', ".-.-."),
];

pub(super) fn morse_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let is_code = text
        .chars()
        .all(|c| matches!(c, '.' | '-' | '/' | '·' | '−' | '–' | ' ' | '\n'));
    if is_code {
        out.push(Row::value(from_morse(&text), "Decoded from Morse code"));
    } else {
        out.push(Row::value(to_morse(&text), "Morse code"));
    }
}

fn to_morse(text: &str) -> String {
    text.to_lowercase()
        .split_whitespace()
        .map(|word| {
            word.chars()
                .filter_map(|c| MORSE.iter().find(|(letter, _)| *letter == c))
                .map(|(_, code)| *code)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" / ")
}

fn from_morse(code: &str) -> String {
    code.replace('·', ".")
        .replace(['−', '–'], "-")
        .split('/')
        .map(|word| {
            word.split_whitespace()
                .map(|code| {
                    MORSE
                        .iter()
                        .find(|(_, known)| *known == code)
                        .map_or('?', |(letter, _)| *letter)
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase()
}

pub(super) fn nato_rows(ask: &Ask, out: &mut Vec<Row>) {
    const WORDS: [&str; 26] = [
        "Alfa", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "India",
        "Juliett", "Kilo", "Lima", "Mike", "November", "Oscar", "Papa", "Quebec", "Romeo",
        "Sierra", "Tango", "Uniform", "Victor", "Whiskey", "X-ray", "Yankee", "Zulu",
    ];
    const DIGITS: [&str; 10] = [
        "Zero", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine",
    ];
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let spelled: Vec<String> = text
        .chars()
        .take(200)
        .map(|c| match c {
            'a'..='z' => WORDS[c as usize - 'a' as usize].to_owned(),
            'A'..='Z' => WORDS[c as usize - 'A' as usize].to_owned(),
            '0'..='9' => DIGITS[c as usize - '0' as usize].to_owned(),
            '-' => "Dash".into(),
            '.' => "Dot".into(),
            '_' => "Underscore".into(),
            '@' => "At".into(),
            c if c.is_whitespace() => "(space)".into(),
            c => c.to_string(),
        })
        .collect();
    out.push(Row::value(spelled.join(" "), "Phonetic alphabet"));
}

/// Splits on separators and on lower-to-upper changes, so `parseHTTPUrl` gives three words.
fn split_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (index, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            // An apostrophe inside a word does not end it: don't -> dont.
            let inside = matches!(c, '\'' | '’')
                && !word.is_empty()
                && chars
                    .get(index + 1)
                    .is_some_and(|next| next.is_alphabetic());
            if !inside && !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            continue;
        }
        let previous = word.chars().last();
        let starts_word = c.is_uppercase()
            && previous.is_some_and(|previous| {
                !previous.is_uppercase()
                    || chars.get(index + 1).is_some_and(|next| next.is_lowercase())
            });
        if starts_word {
            words.push(std::mem::take(&mut word));
        }
        word.push(c);
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn title_case(text: &str) -> String {
    const MINOR: [&str; 16] = [
        "a", "an", "the", "and", "but", "or", "for", "nor", "on", "at", "to", "by", "in", "of",
        "vs", "with",
    ];
    let mut first = true;
    text.to_lowercase()
        .split_inclusive(char::is_whitespace)
        .map(|word| {
            let minor = !first && MINOR.contains(&word.trim());
            first = false;
            if minor {
                word.to_owned()
            } else {
                capitalize(word)
            }
        })
        .collect()
}

fn sentence_case(text: &str) -> String {
    let mut start = true;
    text.to_lowercase()
        .chars()
        .flat_map(|c| {
            let upper = start && c.is_alphabetic();
            if c.is_alphanumeric() {
                start = false;
            } else if matches!(c, '.' | '!' | '?' | '\n') {
                start = true;
            }
            if upper {
                c.to_uppercase().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacements_are_bounded_before_expansion() {
        let full = "x".repeat(crate::plugins::MAX_INPUT_BYTES);
        assert_eq!(replacement_count(&full, "x", &"a".repeat(4096)), None);
        assert_eq!(replacement_count(&full, "xx", "é"), Some(full.len() / 2));
        assert_eq!(replacement_count(&full, "xx", ""), Some(full.len() / 2));
        assert_eq!(replacement_count(&(full + "x"), "x", ""), None);
    }

    #[test]
    fn a_diff_keeps_shared_lines_and_counts_changes() {
        let (report, added, removed) = diff_lines("a\nb\nc\nd", "a\nx\nc\nd\ne").unwrap();
        assert_eq!((added, removed), (2, 1));
        assert_eq!(report, "- b\n+ x\n  c\n  d\n+ e");
        assert_eq!(diff_lines("a\nb", "a\nb").unwrap(), (String::new(), 0, 0));
        assert_eq!(diff_lines("", "a").unwrap(), ("+ a".into(), 1, 0));
        let long = "x\n".repeat(5_000);
        assert_eq!(diff_lines(&long, &long).unwrap().1, 0);
        assert!(diff_lines(&"a\n".repeat(5_000), &"b\n".repeat(5_000)).is_none());
    }

    #[test]
    fn words_split_on_separators_and_humps() {
        for text in [
            "parse http url",
            "parseHttpUrl",
            "parse_http-url",
            "Parse HTTP URL",
        ] {
            let lower: Vec<String> = split_words(text).iter().map(|w| w.to_lowercase()).collect();
            assert_eq!(lower, ["parse", "http", "url"], "{text}");
        }
        assert_eq!(split_words("parseHTTPUrl"), ["parse", "HTTP", "Url"]);
        assert_eq!(split_words("don't stop"), ["dont", "stop"]);
        assert!(split_words(" - ").is_empty());
    }

    #[test]
    fn prose_cases_keep_punctuation() {
        assert_eq!(
            title_case("the lord OF the rings, part two"),
            "The Lord of the Rings, Part Two"
        );
        assert_eq!(
            sentence_case("HELLO there. how ARE you?"),
            "Hello there. How are you?"
        );
        assert_eq!(capitalize("élan"), "Élan");
    }

    #[test]
    fn morse_round_trips() {
        assert_eq!(to_morse("SOS now"), "... --- ... / -. --- .--");
        assert_eq!(from_morse("... --- ... / -. --- .--"), "SOS NOW");
        for (letter, code) in MORSE {
            assert_eq!(from_morse(code), letter.to_uppercase().to_string());
        }
    }

    #[test]
    fn fancy_styles_cover_every_letter() {
        let letters = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        for c in letters.chars() {
            assert_ne!(styled_char(c, 0x1D538, 0x1D552, 0x1D7D8), c);
            assert_ne!(styled_char(c, 0x1D400, 0x1D41A, 0x1D7CE), c);
        }
        assert_eq!(styled_char('R', 0x1D538, 0x1D552, 0), 'ℝ');
        assert_eq!(upside_down("Hi!"), "¡ᴉɥ");
    }

    #[test]
    fn email_detection_is_strict() {
        assert!(is_email("a.b+c@mail.example.com"));
        for bad in ["a@b", "@x.com", "a@.com", "a b@x.com", "a@x.c"] {
            assert!(!is_email(bad), "{bad}");
        }
    }

    #[test]
    fn lorem_has_the_requested_length() {
        assert_eq!(lorem_words(100).split(' ').count(), 100);
        assert!(lorem_words(5).starts_with("Lorem ipsum"));
        assert_ne!(lorem_paragraph(0), lorem_paragraph(1));
    }
}
