use std::cell::RefCell;
use std::collections::HashMap;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use super::routing::strip_file_operator_tokens;
use super::{MAX_RESULTS, QueryContext, ResultItem, ViewMode, frecency_identity};

thread_local! {
    static MATCHER: RefCell<Matcher> = RefCell::new(Matcher::new(Config::DEFAULT));
}

struct RankedCandidate {
    item: ResultItem,
    title_lower: String,
}

fn root_empty_section_rank(item: &ResultItem) -> u8 {
    match item.provider_id {
        "system_commands" if item.badge == "Command" || item.badge == "Settings" => 0,
        "apps" => 1,
        "windows_open" => 2,
        "quicklinks" if item.badge != "Snippet" => 3,
        "quicklinks" => 4,
        "system_commands" => 5,
        _ => 6,
    }
}

pub(super) fn rank_results(
    items: Vec<ResultItem>,
    frecency: &HashMap<String, f64>,
    ctx: &QueryContext,
) -> Option<(Vec<ResultItem>, usize, usize)> {
    let stripped;
    let q = if matches!(ctx.mode, ViewMode::Files) {
        stripped = strip_file_operator_tokens(&ctx.query);
        stripped.trim()
    } else {
        ctx.query.trim()
    };
    let is_smart_paste = matches!(ctx.mode, ViewMode::SmartPaste);
    let in_plugin_view = matches!(ctx.mode, ViewMode::Extension { .. });
    let is_plugin_list = in_plugin_view && q.is_empty();
    let q_lower = if is_smart_paste {
        String::new()
    } else {
        q.to_lowercase()
    };
    let pattern = (!q.is_empty() && !is_smart_paste)
        .then(|| Pattern::parse(q, CaseMatching::Smart, Normalization::Smart));
    let mut utf32_buf = Vec::new();
    let mut acronym_scratch = String::new();
    let mut kw_scratch = String::new();
    let mut scoped_key_scratch = String::new();
    let mut ranked = Vec::with_capacity(items.len());
    let mut fav_hits: Vec<(usize, RankedCandidate)> = Vec::new();
    let mut frecency_hits: Vec<(RankedCandidate, i64)> = Vec::new();

    let mut fav_index: HashMap<&str, usize> = HashMap::with_capacity(ctx.prefs.favorites.len());
    for (idx, id) in ctx.prefs.favorites.iter().enumerate() {
        fav_index.entry(id.as_str()).or_insert(idx);
    }

    for mut item in items {
        if ctx.is_cancelled() {
            return None;
        }
        let title_lower = item.title.to_lowercase();
        // These rows are computed from the query, so matching it against them again would
        // only shuffle the order their provider chose.
        let is_computed = is_smart_paste
            || is_plugin_list
            || item.id.starts_with(crate::plugins::EPHEMERAL_PREFIX);
        if is_computed {
            ranked.push(RankedCandidate { item, title_lower });
            continue;
        }
        let fav_pos = fav_index.get(item.id.as_str()).copied();
        let alias_opt = ctx.prefs.aliases.get(&item.id).map(String::as_str);

        let mut match_bonus = 0i64;
        if let Some(p) = pattern.as_ref() {
            match_bonus = MATCHER.with(|cell| {
                let mut matcher = cell.borrow_mut();
                score_item_match(
                    &item,
                    &title_lower,
                    &q_lower,
                    p,
                    &mut matcher,
                    &mut utf32_buf,
                    &mut acronym_scratch,
                    &mut kw_scratch,
                )
            });
        }
        if !q_lower.is_empty()
            && let Some(alias) = alias_opt
        {
            if alias == q_lower {
                match_bonus = match_bonus.saturating_add(65_000);
            } else if alias.starts_with(&q_lower) {
                match_bonus = match_bonus.saturating_add(25_000);
            }
        }
        if !q.is_empty() && item.score <= 0 && match_bonus == 0 {
            continue;
        }
        let frequency = frecency_identity(&item.id)
            .filter(|_| !frecency.is_empty())
            .map_or(0.0, |key| {
                scoped_key_scratch.clear();
                scoped_key_scratch.push_str(item.provider_id);
                scoped_key_scratch.push(':');
                scoped_key_scratch.push_str(key);
                let direct = frecency.get(key).copied().unwrap_or_default();
                direct.max(
                    frecency
                        .get(scoped_key_scratch.as_str())
                        .copied()
                        .unwrap_or_default(),
                )
            });
        let frecency_bonus = (frequency * 1_500.0) as i64;
        let fav_tie_bonus = if fav_pos.is_some() { 800 } else { 0 };
        let effective_bonus = if ctx.mode.is_root() && item.provider_id == "files" {
            match_bonus.min(12_000)
        } else {
            match_bonus
        };
        item.score = item
            .score
            .saturating_add(effective_bonus)
            .saturating_add(frecency_bonus)
            .saturating_add(fav_tie_bonus);

        let candidate = RankedCandidate { item, title_lower };
        if ctx.mode.is_root() && q.is_empty() {
            if let Some(pos) = fav_pos {
                if ctx.prefs.hide_favorites_in_root {
                    // The Favorites Dock above the list already shows these rows.
                    continue;
                }
                fav_hits.push((pos, candidate));
            } else if frecency_bonus > 0 {
                frecency_hits.push((candidate, frecency_bonus));
            } else {
                ranked.push(candidate);
            }
        } else {
            ranked.push(candidate);
        }
    }

    if ctx.mode.is_root() && q.is_empty() {
        fav_hits.sort_by_key(|(pos, _)| *pos);
        frecency_hits.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.0.item.score.cmp(&a.0.item.score))
                .then_with(|| a.0.title_lower.cmp(&b.0.title_lower))
        });
        let suggestion_cap = 6;
        let overflow: Vec<RankedCandidate> = if frecency_hits.len() > suggestion_cap {
            frecency_hits
                .drain(suggestion_cap..)
                .map(|(item, _)| item)
                .collect()
        } else {
            Vec::new()
        };
        ranked.extend(overflow);
        let keep = MAX_RESULTS.saturating_sub(fav_hits.len() + frecency_hits.len());
        keep_top_and_sort(&mut ranked, keep, |a, b| {
            root_empty_section_rank(&a.item)
                .cmp(&root_empty_section_rank(&b.item))
                .then_with(|| b.item.score.cmp(&a.item.score))
                .then_with(|| a.title_lower.cmp(&b.title_lower))
        });
        let favorite_count = fav_hits.len().min(MAX_RESULTS);
        let suggestion_count = frecency_hits
            .len()
            .min(MAX_RESULTS.saturating_sub(favorite_count));
        let mut out: Vec<ResultItem> = fav_hits.into_iter().map(|(_, c)| c.item).collect();
        out.extend(frecency_hits.into_iter().map(|(c, _)| c.item));
        out.extend(ranked.into_iter().map(|c| c.item));
        out.truncate(MAX_RESULTS);
        return Some((out, favorite_count, suggestion_count));
    }

    if ctx.mode.is_root() {
        keep_top_and_sort(&mut ranked, MAX_RESULTS, |a, b| {
            let bucket = |it: &ResultItem| match it.provider_id {
                "calculator" => 0u8,
                "files" => 2u8,
                _ => 1u8,
            };
            bucket(&a.item)
                .cmp(&bucket(&b.item))
                .then_with(|| b.item.score.cmp(&a.item.score))
                .then_with(|| a.title_lower.cmp(&b.title_lower))
        });
    } else {
        // The plugin list must reach its last entry; other lists are searched, not scrolled.
        let limit = if in_plugin_view {
            crate::plugins::MAX_VIEW_ROWS
        } else {
            MAX_RESULTS
        };
        keep_top_and_sort(&mut ranked, limit, |a, b| {
            b.item
                .score
                .cmp(&a.item.score)
                .then_with(|| a.title_lower.cmp(&b.title_lower))
        });
    }
    Some((ranked.into_iter().map(|c| c.item).collect(), 0, 0))
}

fn keep_top_and_sort(
    ranked: &mut Vec<RankedCandidate>,
    limit: usize,
    mut cmp: impl FnMut(&RankedCandidate, &RankedCandidate) -> std::cmp::Ordering,
) {
    if ranked.len() > limit {
        if limit == 0 {
            ranked.clear();
            return;
        }
        ranked.select_nth_unstable_by(limit, &mut cmp);
        ranked.truncate(limit);
    }
    ranked.sort_by(cmp);
}

#[allow(clippy::too_many_arguments)]
fn score_item_match(
    item: &ResultItem,
    title_lower: &str,
    q_lower: &str,
    pattern: &Pattern,
    matcher: &mut Matcher,
    buf: &mut Vec<char>,
    acronym_scratch: &mut String,
    kw_scratch: &mut String,
) -> i64 {
    let mut bonus: i64 = 0;
    if title_lower == q_lower {
        bonus += 50_000;
    } else if title_lower.starts_with(q_lower) {
        bonus += 20_000;
    } else if (2..=16).contains(&q_lower.len()) {
        fill_acronym(&item.title, acronym_scratch);
        if acronym_scratch.as_str() == q_lower {
            bonus += 22_000;
        } else if acronym_scratch.starts_with(q_lower) {
            bonus += 18_000 + (2_000 / (acronym_scratch.len().max(1) as i64));
        }
    }
    if title_lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w.starts_with(q_lower) && !w.is_empty())
    {
        bonus += 6_000;
    }
    if let Some(s) = pattern.score(Utf32Str::new(&item.title, buf), matcher) {
        bonus += i64::from(s) * 20;
    }
    let best_kw = item
        .keywords
        .iter()
        .filter_map(|k| {
            kw_scratch.clear();
            kw_scratch.push_str(k);
            pattern.score(Utf32Str::new(kw_scratch.as_str(), buf), matcher)
        })
        .max()
        .unwrap_or(0);
    bonus += i64::from(best_kw) * 14;
    if let Some(s) = pattern.score(Utf32Str::new(&item.subtitle, buf), matcher) {
        bonus += i64::from(s) * 6;
    }
    bonus
}

fn fill_acronym(title: &str, out: &mut String) {
    out.clear();
    let (mut prev_sep, mut prev_lower) = (true, false);
    for ch in title.chars() {
        if !ch.is_alphanumeric() {
            prev_sep = true;
            prev_lower = false;
            continue;
        }
        if prev_sep || (prev_lower && ch.is_uppercase()) {
            out.extend(ch.to_lowercase());
        }
        prev_sep = false;
        prev_lower = ch.is_lowercase();
    }
}
