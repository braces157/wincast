//! Emoji, symbols and kaomoji. Enter pastes into the app that was active.

use anyhow::{Result, anyhow};

use super::provider::starts_with_ci;
use super::{Ask, Row, Run, lock};
use crate::core::now_epoch_secs;
use crate::core::types::ExecOutcome;

const EMOJI: &str = include_str!("data/emoji.tsv");
const SYMBOLS: &str = include_str!("data/symbols.tsv");
const KAOMOJI: &str = include_str!("data/kaomoji.tsv");
const EMOJI_ID: &str = "emoji";
const SYMBOL_ID: &str = "symbols";
const KAOMOJI_ID: &str = "kaomoji";
const MAX_ROWS: usize = 50;
const MAX_RECENT: usize = 24;

struct Glyph {
    text: &'static str,
    name: &'static str,
    more: &'static str,
}

fn glyphs(table: &'static str) -> impl Iterator<Item = Glyph> {
    table.lines().filter_map(|line| {
        let mut parts = line.split('\t');
        Some(Glyph {
            text: parts.next()?,
            name: parts.next()?,
            more: parts.next().unwrap_or_default(),
        })
    })
}

/// Lower is better. `None` when some word of the query matches nothing.
fn rank(glyph: &Glyph, words: &[&str]) -> Option<u32> {
    let mut total = 0;
    for word in words {
        let best = |text: &str, whole: u32, start: u32| {
            text.split([' ', '-', ':'])
                .filter(|part| starts_with_ci(part, word))
                .map(|part| {
                    if part.len() == word.len() {
                        whole
                    } else {
                        start
                    }
                })
                .min()
        };
        total += [best(glyph.name, 0, 2), best(glyph.more, 1, 3)]
            .into_iter()
            .flatten()
            .min()?;
    }
    // Among equal matches the shorter name is the plainer choice.
    Some(total * 100 + glyph.name.split(' ').count() as u32)
}

fn push(glyph: &Glyph, out: &mut Vec<Row>) {
    let mut name = glyph.name.to_owned();
    if let Some(first) = name.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    out.push(
        Row::call(
            format!("{}  {name}", glyph.text),
            glyph.more,
            "use",
            "Paste into Active App",
            glyph.text,
        )
        .text(glyph.text)
        .action("copy", "Copy", "Ctrl+Shift+C"),
    );
}

fn rows(ask: &Ask, plugin: &str, table: &'static str, out: &mut Vec<Row>) {
    let words: Vec<&str> = ask.text.split_whitespace().collect();
    if words.is_empty() {
        let recent = lock(ask.storage)
            .list_plugin_entries(plugin)
            .unwrap_or_default();
        for entry in &recent {
            if let Some(glyph) = glyphs(table).find(|glyph| glyph.text == entry.body) {
                push(&glyph, out);
            }
        }
        glyphs(table)
            .filter(|glyph| recent.iter().all(|entry| entry.body != glyph.text))
            .take(MAX_ROWS.saturating_sub(out.len()))
            .for_each(|glyph| push(&glyph, out));
        return;
    }
    // Typing or pasting the character itself shows its name.
    if let Some(glyph) = glyphs(table).find(|glyph| glyph.text == ask.text) {
        push(&glyph, out);
        return;
    }
    let mut found: Vec<(u32, Glyph)> = glyphs(table)
        .filter_map(|glyph| Some((rank(&glyph, &words)?, glyph)))
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    found
        .iter()
        .take(MAX_ROWS)
        .for_each(|(_, glyph)| push(glyph, out));
}

pub(super) fn emoji_rows(ask: &Ask, out: &mut Vec<Row>) {
    rows(ask, EMOJI_ID, EMOJI, out);
}

pub(super) fn symbol_rows(ask: &Ask, out: &mut Vec<Row>) {
    rows(ask, SYMBOL_ID, SYMBOLS, out);
}

pub(super) fn kaomoji_rows(ask: &Ask, out: &mut Vec<Row>) {
    rows(ask, KAOMOJI_ID, KAOMOJI, out);
}

fn use_glyph(run: &Run, plugin: &str) -> Result<ExecOutcome> {
    if run.action != "use" {
        return Err(anyhow!("Unknown action {}", run.action));
    }
    lock(&run.env.storage).remember_plugin_entry(
        plugin,
        run.payload,
        now_epoch_secs(),
        MAX_RECENT,
    )?;
    Ok(ExecOutcome::PasteText(run.payload.to_owned()))
}

pub(super) fn run_emoji(run: &Run) -> Result<ExecOutcome> {
    use_glyph(run, EMOJI_ID)
}

pub(super) fn run_symbol(run: &Run) -> Result<ExecOutcome> {
    use_glyph(run, SYMBOL_ID)
}

pub(super) fn run_kaomoji(run: &Run) -> Result<ExecOutcome> {
    use_glyph(run, KAOMOJI_ID)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn best(table: &'static str, query: &str) -> Vec<&'static str> {
        let words: Vec<&str> = query.split_whitespace().collect();
        let mut found: Vec<_> = glyphs(table)
            .filter_map(|glyph| Some((rank(&glyph, &words)?, glyph.text)))
            .collect();
        found.sort_by_key(|(rank, _)| *rank);
        found.into_iter().map(|(_, text)| text).collect()
    }

    #[test]
    fn tables_have_names_with_optional_keywords_and_no_repeats() {
        for (table, least) in [(EMOJI, 1_800), (SYMBOLS, 200), (KAOMOJI, 50)] {
            let all: Vec<_> = glyphs(table).collect();
            assert!(all.len() > least);
            assert_eq!(all.len(), table.lines().count());
            let unique: std::collections::HashSet<_> = all.iter().map(|glyph| glyph.text).collect();
            assert_eq!(unique.len(), all.len());
        }
    }

    #[test]
    fn plain_words_find_the_obvious_glyph() {
        for (query, expected) in [
            ("fire", "🔥"),
            ("thumbs up", "👍"),
            ("rocket", "🚀"),
            ("pizza", "🍕"),
            ("vietnam", "🇻🇳"),
        ] {
            assert_eq!(best(EMOJI, query)[0], expected, "{query}");
        }
        assert!(best(EMOJI, "lol").contains(&"😂"));
        assert_eq!(best(SYMBOLS, "right arrow")[0], "→");
        assert_eq!(best(SYMBOLS, "pi")[0], "π");
        assert_eq!(best(KAOMOJI, "shrug")[0], "¯\\_(ツ)_/¯");
        assert!(best(EMOJI, "zzzqqq").is_empty());
    }
}
