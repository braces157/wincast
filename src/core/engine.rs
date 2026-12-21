use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread;

use anyhow::{Result, bail};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::core::storage::{Storage, frecency_identity, now_epoch_secs};
use crate::core::types::{
    ExecEnv, ExecOutcome, PreviewContent, QueryContext, ResultItem, SearchPrefs, ViewMode,
};
use crate::providers::Provider;

pub const MAX_RESULTS: usize = 50;
const FRECENCY_CACHE_TTL_SECS: i64 = 5;

thread_local! {
    static MATCHER: RefCell<Matcher> = RefCell::new(Matcher::new(Config::DEFAULT));
}

struct FrecencyCache {
    now_epoch: i64,
    loaded_at: i64,
    scores: Arc<HashMap<String, f64>>,
}

#[derive(Debug, Clone)]
struct RouteDecision {
    mode: ViewMode,
    effective_query: String,
}

struct RankedCandidate {
    item: ResultItem,
    title_lower: String,
}

#[derive(Debug, Clone)]
pub struct QueryRequest {
    pub raw_query: String,
    pub mode: ViewMode,
    pub generation: u64,
}

#[derive(Debug, Clone)]
pub struct QueryResponse {
    pub generation: u64,
    pub mode: ViewMode,
    pub routed_query: Option<String>,
    pub is_empty_query: bool,
    pub favorite_count: usize,
    pub suggestion_count: usize,
    pub results: Vec<ResultItem>,
}

pub struct SearchEngine {
    providers: Vec<Arc<dyn Provider>>,
    storage: Arc<Mutex<Storage>>,
    cancel_gen: Arc<AtomicU64>,
    prefs: RwLock<SearchPrefs>,
    frecency_cache: Mutex<Option<FrecencyCache>>,
}

impl SearchEngine {
    pub fn new(providers: Vec<Arc<dyn Provider>>, storage: Arc<Mutex<Storage>>) -> Self {
        Self {
            providers,
            storage,
            cancel_gen: Arc::new(AtomicU64::new(0)),
            prefs: RwLock::new(SearchPrefs::default()),
            frecency_cache: Mutex::new(None),
        }
    }

    pub fn prefs(&self) -> SearchPrefs {
        self.prefs.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_prefs(&self, prefs: SearchPrefs) {
        *self.prefs.write().unwrap_or_else(|e| e.into_inner()) = prefs;
    }

    pub fn update_prefs(&self, f: impl FnOnce(&mut SearchPrefs)) {
        let before = self.prefs();
        let mut edited = before.clone();
        f(&mut edited);

        // A callback can read preferences or trigger another update. Commit
        // only fields it changed so unrelated concurrent edits survive.
        let mut current = self.prefs.write().unwrap_or_else(|e| e.into_inner());
        macro_rules! merge_changes {
            ($($field:ident),+ $(,)?) => {
                let SearchPrefs { $($field),+ } = edited;
                $(if $field != before.$field {
                    current.$field = $field;
                })+
            };
        }
        merge_changes!(
            root_include_files,
            root_max_files,
            disabled_providers,
            enable_live_currency_rates,
            clipboard_enabled,
            file_filter,
            clipboard_filter,
            folder_scope,
            favorites,
            aliases,
        );
    }

    pub fn invalidate_frecency_cache(&self) {
        *self
            .frecency_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn frecency_scores(&self, now_epoch: i64) -> Arc<HashMap<String, f64>> {
        let wall_now = now_epoch_secs();
        {
            let guard = self
                .frecency_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(cache) = guard.as_ref()
                && wall_now.saturating_sub(cache.loaded_at) < FRECENCY_CACHE_TTL_SECS
                && now_epoch.abs_diff(cache.now_epoch) <= FRECENCY_CACHE_TTL_SECS as u64
            {
                return Arc::clone(&cache.scores);
            }
        }
        let scores = Arc::new(
            self.storage
                .lock()
                .ok()
                .and_then(|s| s.all_frecency_scores(now_epoch).ok())
                .unwrap_or_default(),
        );
        *self
            .frecency_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(FrecencyCache {
            now_epoch,
            loaded_at: wall_now,
            scores: Arc::clone(&scores),
        });
        scores
    }

    pub fn build_preview(&self, provider_id: &str, item_id: &str) -> PreviewContent {
        match provider_id {
            "files" => crate::providers::files_search::resolve_file_preview(item_id),
            _ => PreviewContent::None,
        }
    }

    pub fn cancel_token(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.cancel_gen)
    }

    pub fn next_generation(&self) -> u64 {
        self.cancel_gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn detect_prefix_switch(raw_query: &str) -> Option<(ViewMode, String)> {
        let trimmed = raw_query.trim_start();
        if let Some(rest) =
            strip_ascii_prefix_ci(trimmed, "f ").or_else(|| trimmed.strip_prefix('\''))
        {
            return Some((ViewMode::Files, rest.trim().to_string()));
        }
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "cb ") {
            return Some((ViewMode::Clipboard, rest.trim().to_string()));
        }
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "ai ") {
            return Some((ViewMode::AiChat, rest.trim().to_string()));
        }
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "sn ") {
            return Some((ViewMode::Snippets, rest.trim().to_string()));
        }
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "ql ") {
            return Some((ViewMode::Quicklinks, rest.trim().to_string()));
        }
        if let Some(rest) =
            strip_ascii_prefix_ci(trimmed, "wm ").or_else(|| strip_ascii_prefix_ci(trimmed, "w "))
        {
            return Some((ViewMode::WindowManager, rest.trim().to_string()));
        }
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "kill ") {
            return Some((ViewMode::KillProcess, rest.trim().to_string()));
        }
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "kp ") {
            return Some((ViewMode::KillProcess, rest.trim().to_string()));
        }
        if let Some(rest) = strip_ascii_prefix_ci(trimmed, "sp ") {
            return Some((ViewMode::SmartPaste, rest.trim().to_string()));
        }
        None
    }

    pub fn route_query(&self, raw_query: &str, current_mode: &ViewMode) -> (ViewMode, String) {
        if !current_mode.is_root() {
            return (current_mode.clone(), raw_query.trim().to_string());
        }
        if let Some(switched) = Self::detect_prefix_switch(raw_query) {
            return switched;
        }
        (ViewMode::Root, raw_query.trim().to_string())
    }

    pub fn query(&self, raw_query: &str, mode: ViewMode) -> Vec<ResultItem> {
        let generation = self.next_generation();
        self.query_with_generation(raw_query, mode, generation, now_epoch_secs())
            .unwrap_or_default()
    }

    pub fn query_with_generation(
        &self,
        raw_query: &str,
        mode: ViewMode,
        generation: u64,
        now_epoch: i64,
    ) -> Option<Vec<ResultItem>> {
        self.query_with_meta(raw_query, mode, generation, now_epoch)
            .map(|(r, _, _)| r)
    }

    pub fn query_with_meta(
        &self,
        raw_query: &str,
        mode: ViewMode,
        generation: u64,
        now_epoch: i64,
    ) -> Option<(Vec<ResultItem>, usize, usize)> {
        let decision = self.route_decision(raw_query, &mode);
        self.query_with_decision(raw_query, mode, generation, now_epoch, &decision)
    }

    fn route_decision(&self, raw_query: &str, current_mode: &ViewMode) -> RouteDecision {
        let (mode, effective_query) = self.route_query(raw_query, current_mode);
        RouteDecision {
            mode,
            effective_query,
        }
    }

    fn query_with_decision(
        &self,
        raw_query: &str,
        mode: ViewMode,
        generation: u64,
        now_epoch: i64,
        decision: &RouteDecision,
    ) -> Option<(Vec<ResultItem>, usize, usize)> {
        if matches!(mode, ViewMode::Settings) {
            return Some((Vec::new(), 0, 0));
        }
        let routed_mode = decision.mode.clone();
        let prefs = self.prefs();
        let ctx = QueryContext {
            raw_query: raw_query.to_string(),
            query: decision.effective_query.clone(),
            mode: routed_mode.clone(),
            generation,
            cancel_gen: Arc::clone(&self.cancel_gen),
            prefs: prefs.clone(),
        };
        if ctx.is_cancelled() {
            return None;
        }

        let mut matched_prefix: Option<(&'static str, String)> = None;
        if routed_mode.is_root() {
            let trimmed_raw = raw_query.trim_start();
            for p in &self.providers {
                if is_provider_disabled(p.id(), &prefs.disabled_providers) {
                    continue;
                }
                if let Some(rest) = p
                    .prefix()
                    .and_then(|pfx| strip_ascii_prefix_ci(trimmed_raw, pfx))
                {
                    matched_prefix = Some((p.id(), rest.trim().to_string()));
                    break;
                }
            }
        }

        let mut items = Vec::new();
        for provider in &self.providers {
            if ctx.is_cancelled() {
                return None;
            }
            if routed_mode.is_root()
                && is_provider_disabled(provider.id(), &prefs.disabled_providers)
            {
                continue;
            }
            if let Some((target_id, ref stripped)) = matched_prefix {
                if provider.id() != target_id {
                    continue;
                }
                let mut pctx = ctx.clone();
                pctx.query = stripped.clone();
                items.extend(provider.query(&pctx));
            } else if provider.supports_mode(&routed_mode) {
                items.extend(provider.query(&ctx));
            }
        }
        if ctx.is_cancelled() {
            return None;
        }

        let frecency = if items.is_empty() || matches!(routed_mode, ViewMode::SmartPaste) {
            None
        } else {
            Some(self.frecency_scores(now_epoch))
        };
        let empty_frecency = HashMap::new();
        let rank_query = matched_prefix
            .as_ref()
            .map(|(_, stripped)| stripped.as_str())
            .unwrap_or(ctx.query.as_str());
        rank_results(
            items,
            rank_query,
            frecency.as_deref().unwrap_or(&empty_frecency),
            &ctx,
        )
    }

    pub fn execute(
        &self,
        provider_id: &str,
        item_id: &str,
        action_id: &str,
        env: &ExecEnv,
    ) -> Result<ExecOutcome> {
        let provider = self
            .providers
            .iter()
            .find(|p| p.id() == provider_id)
            .ok_or_else(|| anyhow::anyhow!("unknown provider: {provider_id}"))?;
        let outcome = provider.execute(item_id, action_id, env)?;
        if !matches!(provider_id, "kill_process" | "smart_paste")
            && let Some(key) = frecency_identity(item_id)
            && let Ok(storage) = env.storage.lock()
        {
            let _ = storage.record_launch(key);
            self.invalidate_frecency_cache();
        }
        Ok(outcome)
    }

    pub fn provider_ids(&self) -> Vec<&'static str> {
        self.providers.iter().map(|p| p.id()).collect()
    }
}

struct MailboxState {
    pending: Option<QueryRequest>,
    closed: bool,
}

pub struct QueryWorker {
    mailbox: Arc<(Mutex<MailboxState>, Condvar)>,
    engine: Arc<SearchEngine>,
}

impl QueryWorker {
    pub fn spawn<F>(engine: Arc<SearchEngine>, on_results: F) -> Self
    where
        F: Fn(QueryResponse) + Send + 'static,
    {
        let mailbox: Arc<(Mutex<MailboxState>, Condvar)> = Arc::new((
            Mutex::new(MailboxState {
                pending: None,
                closed: false,
            }),
            Condvar::new(),
        ));
        let worker_mailbox = Arc::clone(&mailbox);
        let worker_engine = Arc::clone(&engine);
        thread::Builder::new()
            .name("wincast-query-worker".to_string())
            .spawn(move || {
                let (lock, cvar) = &*worker_mailbox;
                loop {
                    let req = {
                        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(req) = state.pending.take() {
                                break Some(req);
                            }
                            if state.closed {
                                break None;
                            }
                            state = cvar.wait(state).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let Some(req) = req else { break };
                    let decision = worker_engine.route_decision(&req.raw_query, &req.mode);
                    let is_empty_query = decision.effective_query.trim().is_empty();
                    let routed_query =
                        (decision.mode != req.mode).then(|| decision.effective_query.clone());
                    let routed_mode = decision.mode.clone();
                    if let Some((results, favorite_count, suggestion_count)) = worker_engine
                        .query_with_decision(
                            &req.raw_query,
                            req.mode,
                            req.generation,
                            now_epoch_secs(),
                            &decision,
                        )
                    {
                        on_results(QueryResponse {
                            generation: req.generation,
                            mode: routed_mode,
                            routed_query,
                            is_empty_query,
                            favorite_count,
                            suggestion_count,
                            results,
                        });
                    }
                }
            })
            .expect("spawn query worker thread");
        Self { mailbox, engine }
    }

    pub fn submit(&self, raw_query: impl Into<String>, mode: ViewMode) -> u64 {
        let raw_query = raw_query.into();
        let (lock, cvar) = &*self.mailbox;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        let generation = self.engine.next_generation();
        state.pending = Some(QueryRequest {
            raw_query,
            mode,
            generation,
        });
        drop(state);
        cvar.notify_one();
        generation
    }

    pub fn cancel_pending(&self) -> u64 {
        self.engine.next_generation()
    }
}

impl Drop for QueryWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.mailbox;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        drop(state);
        cvar.notify_all();
    }
}

fn strip_ascii_prefix_ci<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    let head = input.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &input[prefix.len()..])
}

fn is_provider_disabled(provider_id: &str, disabled: &std::collections::HashSet<String>) -> bool {
    match provider_id {
        "system_commands" => false,
        "quicklinks" => disabled.contains("quicklinks") && disabled.contains("snippets"),
        other => disabled.contains(other),
    }
}

fn strip_file_operator_tokens(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    for tok in query.split_whitespace() {
        if tok.starts_with('!')
            || strip_ascii_prefix_ci(tok, "ext:").is_some()
            || strip_ascii_prefix_ci(tok, "type:").is_some()
            || ["folder:", "folders:", "dir:", "file:", "files:"]
                .iter()
                .any(|op| tok.eq_ignore_ascii_case(op))
        {
            continue;
        }
        if let Some(rest) = strip_ascii_prefix_ci(tok, "folder:")
            .or_else(|| strip_ascii_prefix_ci(tok, "dir:"))
            .or_else(|| strip_ascii_prefix_ci(tok, "file:"))
        {
            if rest.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&rest.to_lowercase());
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(tok);
    }
    out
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

fn rank_results(
    items: Vec<ResultItem>,
    query: &str,
    frecency: &HashMap<String, f64>,
    ctx: &QueryContext,
) -> Option<(Vec<ResultItem>, usize, usize)> {
    let stripped = if matches!(ctx.mode, ViewMode::Files) {
        strip_file_operator_tokens(query)
    } else {
        query.trim().to_string()
    };
    let q = stripped.trim();
    let is_smart_paste = matches!(ctx.mode, ViewMode::SmartPaste);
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
        if is_smart_paste {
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

    // Raycast-style empty Root: Favorites -> Suggestions -> strictly grouped sections.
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

    // Raycast-style typed Root: Calculator -> relevance-ordered Results -> inline Files.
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
        keep_top_and_sort(&mut ranked, MAX_RESULTS, |a, b| {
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

pub fn ensure_known_action<'a>(action_id: &'a str, allowed: &[&str]) -> Result<&'a str> {
    if allowed.contains(&action_id) {
        Ok(action_id)
    } else {
        bail!("unsupported action: {action_id}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::{IconSource, PreviewContent};
    use std::sync::mpsc;

    struct StaticProvider {
        id: &'static str,
        mode: ViewMode,
        items: Vec<ResultItem>,
        abort_check: bool,
    }

    impl Provider for StaticProvider {
        fn id(&self) -> &'static str {
            self.id
        }
        fn supports_mode(&self, mode: &ViewMode) -> bool {
            *mode == self.mode
        }
        fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
            if self.abort_check {
                ctx.cancel_gen.fetch_add(1, Ordering::SeqCst);
            }
            self.items.clone()
        }
        fn execute(&self, _: &str, _: &str, _: &ExecEnv) -> Result<ExecOutcome> {
            Ok(ExecOutcome::Hide)
        }
    }

    fn item(id: &str, title: &str) -> ResultItem {
        ResultItem {
            id: id.into(),
            provider_id: "apps",
            title: title.into(),
            subtitle: String::new(),
            badge: "App".into(),
            icon: IconSource::None,
            score: 0,
            preview: PreviewContent::None,
            actions: Vec::new(),
            keywords: Vec::new(),
        }
    }

    #[test]
    fn dynamic_execution_payload_is_not_frecency_identity() {
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let provider = Arc::new(StaticProvider {
            id: "test",
            mode: ViewMode::Root,
            abort_check: false,
            items: vec![item("app:a", "Alpha"), item("script:x::arg=other", "Zulu")],
        });
        let engine = SearchEngine::new(vec![provider], storage.clone());
        let env = ExecEnv::new(0, storage.clone(), Default::default());
        assert_eq!(engine.query("", ViewMode::Root)[0].id, "app:a");
        for id in [
            "util:copy:private",
            "util:secret:private",
            "ai:ask:private",
            "ai:private",
            "script:x::arg=private",
        ] {
            engine.execute("test", id, "run", &env).unwrap();
        }
        assert_eq!(
            engine.query("", ViewMode::Root)[0].id,
            "script:x::arg=other"
        );
        let scores = storage
            .lock()
            .unwrap()
            .all_frecency_scores(now_epoch_secs())
            .unwrap();
        assert_eq!(scores.len(), 2);
        assert!(scores.contains_key("ai:ask") && scores.contains_key("script:x"));
    }

    #[test]
    fn worker_latest_generation_wins_under_barrier() {
        use std::sync::Barrier;
        struct BlockingProvider(Barrier);
        impl Provider for BlockingProvider {
            fn id(&self) -> &'static str {
                "apps"
            }
            fn supports_mode(&self, _: &ViewMode) -> bool {
                true
            }
            fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
                if ctx.query == "first" {
                    self.0.wait();
                    self.0.wait();
                }
                vec![item(&ctx.query, &ctx.query)]
            }
            fn execute(&self, _: &str, _: &str, _: &ExecEnv) -> Result<ExecOutcome> {
                unreachable!()
            }
        }
        let provider = Arc::new(BlockingProvider(Barrier::new(2)));
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let engine = Arc::new(SearchEngine::new(vec![provider.clone()], storage));
        let (tx, rx) = mpsc::channel();
        let worker = QueryWorker::spawn(engine, move |r| tx.send(r).unwrap());
        worker.submit("first", ViewMode::Root);
        provider.0.wait();
        worker.submit("second", ViewMode::Root);
        let latest = worker.submit("third", ViewMode::Root);
        provider.0.wait();
        let result = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(result.generation, latest);
        assert_eq!(result.results[0].id, "third");
    }

    #[test]
    fn acronym_prefix_priority_and_frecency_top_50() {
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let prov = Arc::new(StaticProvider {
            id: "apps",
            mode: ViewMode::Root,
            abort_check: false,
            items: vec![
                item("app:vsc", "Visual Studio Code"),
                item("app:wt", "Windows Terminal"),
                item("app:other", "Very Slow Converter Utility"),
                item("app:vivaldi", "Vivaldi Browser"),
            ],
        });
        let engine = SearchEngine::new(vec![prov], Arc::clone(&storage));
        assert_eq!(engine.query("vs", ViewMode::Root)[0].id, "app:vsc");
        assert_eq!(engine.query("wt", ViewMode::Root)[0].id, "app:wt");

        let now = 1_700_000_000;
        for _ in 0..8 {
            storage
                .lock()
                .unwrap()
                .record_launch_at("app:55", now - 60)
                .unwrap();
        }
        let items = (0..80)
            .map(|i| item(&format!("app:{i}"), &format!("Tool {i}")))
            .collect();
        let engine2 = SearchEngine::new(
            vec![Arc::new(StaticProvider {
                id: "apps",
                mode: ViewMode::Root,
                items,
                abort_check: false,
            })],
            storage,
        );
        let generation = engine2.next_generation();
        let res = engine2
            .query_with_generation("Tool", ViewMode::Root, generation, now)
            .unwrap();
        assert_eq!((res.len(), res[0].id.as_str()), (MAX_RESULTS, "app:55"));
    }

    #[test]
    fn prefix_routing_atomic_abort_and_worker() {
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let engine = SearchEngine::new(vec![], Arc::clone(&storage));
        assert_eq!(
            engine.route_query("f report.pdf", &ViewMode::Root),
            (ViewMode::Files, "report.pdf".into())
        );
        assert_eq!(
            engine.route_query("'Cargo.toml", &ViewMode::Root),
            (ViewMode::Files, "Cargo.toml".into())
        );
        assert_eq!(
            engine.route_query("cb hello", &ViewMode::Root),
            (ViewMode::Clipboard, "hello".into())
        );
        assert_eq!(
            engine.route_query("ai rust", &ViewMode::Root),
            (ViewMode::AiChat, "rust".into())
        );
        assert_eq!(
            engine.route_query("kill chrome", &ViewMode::Root),
            (ViewMode::KillProcess, "chrome".into())
        );
        assert_eq!(
            engine.route_query("Kill ", &ViewMode::Root),
            (ViewMode::KillProcess, "".into())
        );
        assert_eq!(
            engine.route_query("kp node", &ViewMode::Root),
            (ViewMode::KillProcess, "node".into())
        );
        assert_eq!(
            engine.route_query("sp 今天天气真不错", &ViewMode::Root),
            (ViewMode::SmartPaste, "今天天气真不错".into())
        );
        assert_eq!(
            engine.route_query("SP ", &ViewMode::Root),
            (ViewMode::SmartPaste, "".into())
        );
        assert_eq!(
            engine.route_query("你好", &ViewMode::Root),
            (ViewMode::Root, "你好".into())
        );
        assert_eq!(
            engine.route_query("éé", &ViewMode::Root),
            (ViewMode::Root, "éé".into())
        );

        let stale = Arc::new(StaticProvider {
            id: "apps",
            mode: ViewMode::Root,
            items: vec![item("app:1", "Notepad")],
            abort_check: true,
        });
        let engine2 = SearchEngine::new(vec![stale], Arc::clone(&storage));
        let generation = engine2.next_generation();
        assert!(
            engine2
                .query_with_generation("note", ViewMode::Root, generation, 1_700_000_000)
                .is_none()
        );

        let live = Arc::new(StaticProvider {
            id: "apps",
            mode: ViewMode::Root,
            items: vec![item("app:np", "Notepad")],
            abort_check: false,
        });
        let (tx, rx) = mpsc::channel();
        let worker = QueryWorker::spawn(
            Arc::new(SearchEngine::new(vec![live], storage)),
            move |resp| {
                let _ = tx.send(resp);
            },
        );
        let g = worker.submit("note", ViewMode::Root);
        let resp = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        assert_eq!(
            (resp.generation, resp.results[0].id.as_str()),
            (g, "app:np")
        );
        assert_eq!(resp.routed_query, None);
    }

    #[test]
    fn preference_callback_runs_unlocked_and_preserves_nested_edits() {
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let engine = SearchEngine::new(vec![], storage);
        engine.update_prefs(|prefs| {
            assert!(engine.prefs.try_read().is_ok());
            engine.update_prefs(|other| other.favorites.push("app:one".into()));
            prefs.root_max_files = 22;
        });
        assert_eq!(engine.prefs().favorites, ["app:one"]);
        assert_eq!(engine.prefs().root_max_files, 22);
    }

    #[test]
    fn disabled_providers_and_file_operator_stripping() {
        assert_eq!(strip_file_operator_tokens("ext:rs !target main"), "main");
        assert_eq!(strip_file_operator_tokens("folder: src"), "src");
        assert_eq!(strip_file_operator_tokens("ext:pdf"), "");

        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let apps = Arc::new(StaticProvider {
            id: "apps",
            mode: ViewMode::Root,
            items: vec![item("app:1", "Alpha")],
            abort_check: false,
        });
        let sys = Arc::new(StaticProvider {
            id: "system_commands",
            mode: ViewMode::Root,
            items: vec![item("sys:settings", "Wincast Settings")],
            abort_check: false,
        });
        let engine = SearchEngine::new(vec![apps, sys], storage);
        engine.update_prefs(|p| {
            p.disabled_providers.insert("apps".into());
            p.disabled_providers.insert("system_commands".into());
        });
        // "apps" is skipped, "system_commands" always remains active for Settings
        assert!(engine.query("Alpha", ViewMode::Root).is_empty());
        assert_eq!(
            engine.query("Settings", ViewMode::Root)[0].id,
            "sys:settings"
        );
    }
}
