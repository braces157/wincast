use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread;

use anyhow::{Result, bail};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::core::storage::{Storage, now_epoch_secs};
use crate::core::types::{
    ExecEnv, ExecOutcome, PreviewContent, QueryContext, ResultItem, SearchPrefs, ViewMode,
};
use crate::providers::Provider;

pub const MAX_RESULTS: usize = 50;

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
}

impl SearchEngine {
    pub fn new(providers: Vec<Arc<dyn Provider>>, storage: Arc<Mutex<Storage>>) -> Self {
        Self {
            providers,
            storage,
            cancel_gen: Arc::new(AtomicU64::new(0)),
            prefs: RwLock::new(SearchPrefs::default()),
        }
    }

    pub fn prefs(&self) -> SearchPrefs {
        self.prefs.read().map(|p| p.clone()).unwrap_or_default()
    }

    pub fn set_prefs(&self, prefs: SearchPrefs) {
        if let Ok(mut guard) = self.prefs.write() {
            *guard = prefs;
        }
    }

    pub fn update_prefs(&self, f: impl FnOnce(&mut SearchPrefs)) {
        if let Ok(mut guard) = self.prefs.write() {
            f(&mut guard);
        }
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
        if let Some(rest) = raw_query.strip_prefix("f ").or_else(|| raw_query.strip_prefix('\'')) {
            return Some((ViewMode::Files, rest.trim().to_string()));
        }
        if let Some(rest) = raw_query.strip_prefix("cb ") {
            return Some((ViewMode::Clipboard, rest.trim().to_string()));
        }
        if let Some(rest) = raw_query.strip_prefix("ai ") {
            return Some((ViewMode::AiChat, rest.trim().to_string()));
        }
        if let Some(rest) = raw_query.strip_prefix("sn ") {
            return Some((ViewMode::Snippets, rest.trim().to_string()));
        }
        if let Some(rest) = raw_query.strip_prefix("ql ") {
            return Some((ViewMode::Quicklinks, rest.trim().to_string()));
        }
        if let Some(rest) = raw_query.strip_prefix("wm ").or_else(|| raw_query.strip_prefix("w ")) {
            return Some((ViewMode::WindowManager, rest.trim().to_string()));
        }
        if let Some(prefix) = raw_query.get(..5)
            && prefix.eq_ignore_ascii_case("kill ")
        {
            return Some((ViewMode::KillProcess, raw_query[5..].trim().to_string()));
        }
        if let Some(prefix) = raw_query.get(..3)
            && prefix.eq_ignore_ascii_case("kp ")
        {
            return Some((ViewMode::KillProcess, raw_query[3..].trim().to_string()));
        }
        if let Some(prefix) = raw_query.get(..3)
            && prefix.eq_ignore_ascii_case("sp ")
        {
            return Some((ViewMode::SmartPaste, raw_query[3..].trim().to_string()));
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
        self.query_with_meta(raw_query, mode, generation, now_epoch).map(|(r, _, _)| r)
    }

    pub fn query_with_meta(
        &self,
        raw_query: &str,
        mode: ViewMode,
        generation: u64,
        now_epoch: i64,
    ) -> Option<(Vec<ResultItem>, usize, usize)> {
        if matches!(mode, ViewMode::Settings) {
            return Some((Vec::new(), 0, 0));
        }
        let (routed_mode, effective_query) = self.route_query(raw_query, &mode);
        let prefs = self.prefs();
        let ctx = QueryContext {
            raw_query: raw_query.to_string(),
            query: effective_query,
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
            for p in &self.providers {
                if is_provider_disabled(p.id(), &prefs.disabled_providers) {
                    continue;
                }
                if let Some(rest) = p.prefix().and_then(|pfx| raw_query.strip_prefix(pfx)) {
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

        let frecency = self
            .storage
            .lock()
            .ok()
            .and_then(|s| s.all_frecency_scores(now_epoch).ok())
            .unwrap_or_default();
        rank_results(items, &ctx.query, &frecency, &ctx)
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
            && let Ok(storage) = env.storage.lock()
        {
            let _ = storage.record_launch(item_id);
        }
        Ok(outcome)
    }

    pub fn provider_ids(&self) -> Vec<&'static str> {
        self.providers.iter().map(|p| p.id()).collect()
    }
}

pub struct QueryWorker {
    tx: mpsc::Sender<QueryRequest>,
    engine: Arc<SearchEngine>,
}

impl QueryWorker {
    pub fn spawn<F>(engine: Arc<SearchEngine>, on_results: F) -> Self
    where
        F: Fn(QueryResponse) + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<QueryRequest>();
        let worker_engine = Arc::clone(&engine);
        thread::Builder::new()
            .name("wincast-query-worker".to_string())
            .spawn(move || {
                while let Ok(mut req) = rx.recv() {
                    while let Ok(newer) = rx.try_recv() {
                        req = newer;
                    }
                    let (routed_mode, effective_query) =
                        worker_engine.route_query(&req.raw_query, &req.mode);
                    let is_empty_query = effective_query.trim().is_empty();
                    let routed_query = (routed_mode != req.mode).then_some(effective_query);
                    if let Some((results, favorite_count, suggestion_count)) = worker_engine
                        .query_with_meta(
                            &req.raw_query,
                            req.mode,
                            req.generation,
                            now_epoch_secs(),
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
        Self { tx, engine }
    }

    pub fn submit(&self, raw_query: impl Into<String>, mode: ViewMode) -> u64 {
        let generation = self.engine.next_generation();
        let _ = self.tx.send(QueryRequest { raw_query: raw_query.into(), mode, generation });
        generation
    }

    pub fn cancel_pending(&self) -> u64 {
        self.engine.next_generation()
    }
}

fn is_provider_disabled(provider_id: &str, disabled: &std::collections::HashSet<String>) -> bool {
    match provider_id {
        "system_commands" => false,
        "quicklinks" => disabled.contains("quicklinks") && disabled.contains("snippets"),
        other => disabled.contains(other),
    }
}

fn strip_file_operator_tokens(query: &str) -> String {
    query
        .split_whitespace()
        .filter_map(|tok| {
            let lower = tok.to_lowercase();
            if lower.starts_with('!')
                || lower.starts_with("ext:")
                || lower.starts_with("type:")
                || matches!(lower.as_str(), "folder:" | "folders:" | "dir:" | "file:" | "files:")
            {
                return None;
            }
            if let Some(rest) = lower
                .strip_prefix("folder:")
                .or_else(|| lower.strip_prefix("dir:"))
                .or_else(|| lower.strip_prefix("file:"))
            {
                return (!rest.is_empty()).then(|| rest.to_string());
            }
            Some(tok.to_string())
        })
        .collect::<Vec<_>>()
        .join(" ")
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
    let q_lower = q.to_lowercase();
    let mut matcher = Matcher::new(Config::DEFAULT);
    let pattern = (!q.is_empty()).then(|| Pattern::parse(q, CaseMatching::Smart, Normalization::Smart));
    let mut utf32_buf = Vec::new();
    let mut ranked = Vec::with_capacity(items.len());
    let mut fav_hits: Vec<(usize, ResultItem)> = Vec::new();
    let mut frecency_hits: Vec<(ResultItem, i64)> = Vec::new();

    let is_smart_paste = matches!(ctx.mode, ViewMode::SmartPaste);
    for mut item in items {
        if ctx.is_cancelled() {
            return None;
        }
        if is_smart_paste {
            ranked.push(item);
            continue;
        }
        let fav_pos = ctx.prefs.favorites.iter().position(|id| id == &item.id);
        let alias_opt = ctx.prefs.aliases.get(&item.id).map(String::as_str);

        let mut match_bonus = pattern
            .as_ref()
            .map(|p| score_item_match(&item, &q_lower, p, &mut matcher, &mut utf32_buf))
            .unwrap_or(0);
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
        let f_direct = frecency.get(&item.id).copied().unwrap_or(0.0);
        let f_scoped = frecency.get(&format!("{}:{}", item.provider_id, item.id)).copied().unwrap_or(0.0);
        let frecency_bonus = (f_direct.max(f_scoped) * 1_500.0) as i64;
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

        if ctx.mode.is_root() && q.is_empty() {
            if let Some(pos) = fav_pos {
                fav_hits.push((pos, item));
            } else if frecency_bonus > 0 {
                frecency_hits.push((item, frecency_bonus));
            } else {
                ranked.push(item);
            }
        } else {
            ranked.push(item);
        }
    }

    // Raycast-style empty Root: Favorites -> Suggestions -> strictly grouped sections.
    if ctx.mode.is_root() && q.is_empty() {
        fav_hits.sort_by_key(|(pos, _)| *pos);
        frecency_hits.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.0.score.cmp(&a.0.score))
                .then_with(|| a.0.title.to_lowercase().cmp(&b.0.title.to_lowercase()))
        });
        let suggestion_cap = 6;
        let overflow: Vec<ResultItem> = if frecency_hits.len() > suggestion_cap {
            frecency_hits.drain(suggestion_cap..).map(|(item, _)| item).collect()
        } else {
            Vec::new()
        };
        ranked.extend(overflow);
        ranked.sort_by(|a, b| {
            root_empty_section_rank(a)
                .cmp(&root_empty_section_rank(b))
                .then_with(|| b.score.cmp(&a.score))
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });
        let favorite_count = fav_hits.len().min(MAX_RESULTS);
        let suggestion_count = frecency_hits.len().min(MAX_RESULTS.saturating_sub(favorite_count));
        let mut out: Vec<ResultItem> = fav_hits.into_iter().map(|(_, item)| item).collect();
        out.extend(frecency_hits.into_iter().map(|(item, _)| item));
        out.extend(ranked);
        out.truncate(MAX_RESULTS);
        return Some((out, favorite_count, suggestion_count));
    }

    // Raycast-style typed Root: Calculator -> relevance-ordered Results -> inline Files.
    if ctx.mode.is_root() {
        ranked.sort_by(|a, b| {
            let bucket = |it: &ResultItem| match it.provider_id {
                "calculator" => 0u8,
                "files" => 2u8,
                _ => 1u8,
            };
            bucket(a)
                .cmp(&bucket(b))
                .then_with(|| b.score.cmp(&a.score))
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });
    } else {
        ranked.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });
    }
    ranked.truncate(MAX_RESULTS);
    Some((ranked, 0, 0))
}

fn score_item_match(
    item: &ResultItem,
    q_lower: &str,
    pattern: &Pattern,
    matcher: &mut Matcher,
    buf: &mut Vec<char>,
) -> i64 {
    let title_lower = item.title.to_lowercase();
    let mut bonus: i64 = 0;
    if title_lower == q_lower {
        bonus += 50_000;
    } else if title_lower.starts_with(q_lower) {
        bonus += 20_000;
    } else if q_lower.len() >= 2 {
        let acronym = extract_acronym(&item.title);
        if acronym == q_lower {
            bonus += 22_000;
        } else if acronym.starts_with(q_lower) {
            bonus += 18_000 + (2_000 / (acronym.len().max(1) as i64));
        }
    }
    if title_lower.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(q_lower) && !w.is_empty()) {
        bonus += 6_000;
    }
    if let Some(s) = pattern.score(Utf32Str::new(&item.title, buf), matcher) {
        bonus += i64::from(s) * 20;
    }
    let best_kw = item.keywords.iter().filter_map(|k| pattern.score(Utf32Str::new(k, buf), matcher)).max().unwrap_or(0);
    bonus += i64::from(best_kw) * 14;
    if let Some(s) = pattern.score(Utf32Str::new(&item.subtitle, buf), matcher) {
        bonus += i64::from(s) * 6;
    }
    bonus
}

fn extract_acronym(title: &str) -> String {
    let mut out = String::new();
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
    out
}

pub fn ensure_known_action<'a>(action_id: &'a str, allowed: &[&str]) -> Result<&'a str> {
    if allowed.contains(&action_id) { Ok(action_id) } else { bail!("unsupported action: {action_id}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::{IconSource, PreviewContent};

    struct StaticProvider {
        id: &'static str,
        mode: ViewMode,
        items: Vec<ResultItem>,
        abort_check: bool,
    }

    impl Provider for StaticProvider {
        fn id(&self) -> &'static str { self.id }
        fn supports_mode(&self, mode: &ViewMode) -> bool { *mode == self.mode }
        fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
            if self.abort_check { ctx.cancel_gen.fetch_add(1, Ordering::SeqCst); }
            self.items.clone()
        }
        fn execute(&self, _: &str, _: &str, _: &ExecEnv) -> Result<ExecOutcome> { Ok(ExecOutcome::Hide) }
    }

    fn item(id: &str, title: &str) -> ResultItem {
        ResultItem {
            id: id.into(), provider_id: "apps", title: title.into(), subtitle: String::new(),
            badge: "App".into(), icon: IconSource::None, score: 0, preview: PreviewContent::None,
            actions: Vec::new(), keywords: Vec::new(),
        }
    }

    #[test]
    fn acronym_prefix_priority_and_frecency_top_50() {
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let prov = Arc::new(StaticProvider {
            id: "apps", mode: ViewMode::Root, abort_check: false,
            items: vec![
                item("app:vsc", "Visual Studio Code"), item("app:wt", "Windows Terminal"),
                item("app:other", "Very Slow Converter Utility"), item("app:vivaldi", "Vivaldi Browser"),
            ],
        });
        let engine = SearchEngine::new(vec![prov], Arc::clone(&storage));
        assert_eq!(engine.query("vs", ViewMode::Root)[0].id, "app:vsc");
        assert_eq!(engine.query("wt", ViewMode::Root)[0].id, "app:wt");

        let now = 1_700_000_000;
        for _ in 0..8 { storage.lock().unwrap().record_launch_at("app:55", now - 60).unwrap(); }
        let items = (0..80).map(|i| item(&format!("app:{i}"), &format!("Tool {i}"))).collect();
        let engine2 = SearchEngine::new(vec![Arc::new(StaticProvider { id: "apps", mode: ViewMode::Root, items, abort_check: false })], storage);
        let generation = engine2.next_generation();
        let res = engine2.query_with_generation("Tool", ViewMode::Root, generation, now).unwrap();
        assert_eq!((res.len(), res[0].id.as_str()), (MAX_RESULTS, "app:55"));
    }

    #[test]
    fn prefix_routing_atomic_abort_and_worker() {
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let engine = SearchEngine::new(vec![], Arc::clone(&storage));
        assert_eq!(engine.route_query("f report.pdf", &ViewMode::Root), (ViewMode::Files, "report.pdf".into()));
        assert_eq!(engine.route_query("'Cargo.toml", &ViewMode::Root), (ViewMode::Files, "Cargo.toml".into()));
        assert_eq!(engine.route_query("cb hello", &ViewMode::Root), (ViewMode::Clipboard, "hello".into()));
        assert_eq!(engine.route_query("ai rust", &ViewMode::Root), (ViewMode::AiChat, "rust".into()));
        assert_eq!(engine.route_query("kill chrome", &ViewMode::Root), (ViewMode::KillProcess, "chrome".into()));
        assert_eq!(engine.route_query("Kill ", &ViewMode::Root), (ViewMode::KillProcess, "".into()));
        assert_eq!(engine.route_query("kp node", &ViewMode::Root), (ViewMode::KillProcess, "node".into()));
        assert_eq!(engine.route_query("sp 今天天气真不错", &ViewMode::Root), (ViewMode::SmartPaste, "今天天气真不错".into()));
        assert_eq!(engine.route_query("SP ", &ViewMode::Root), (ViewMode::SmartPaste, "".into()));
        assert_eq!(engine.route_query("你好", &ViewMode::Root), (ViewMode::Root, "你好".into()));
        assert_eq!(engine.route_query("éé", &ViewMode::Root), (ViewMode::Root, "éé".into()));

        let stale = Arc::new(StaticProvider { id: "apps", mode: ViewMode::Root, items: vec![item("app:1", "Notepad")], abort_check: true });
        let engine2 = SearchEngine::new(vec![stale], Arc::clone(&storage));
        let generation = engine2.next_generation();
        assert!(engine2.query_with_generation("note", ViewMode::Root, generation, 1_700_000_000).is_none());

        let live = Arc::new(StaticProvider { id: "apps", mode: ViewMode::Root, items: vec![item("app:np", "Notepad")], abort_check: false });
        let (tx, rx) = mpsc::channel();
        let worker = QueryWorker::spawn(Arc::new(SearchEngine::new(vec![live], storage)), move |resp| { let _ = tx.send(resp); });
        let g = worker.submit("note", ViewMode::Root);
        let resp = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        assert_eq!((resp.generation, resp.results[0].id.as_str()), (g, "app:np"));
        assert_eq!(resp.routed_query, None);
    }

    #[test]
    fn disabled_providers_and_file_operator_stripping() {
        assert_eq!(strip_file_operator_tokens("ext:rs !target main"), "main");
        assert_eq!(strip_file_operator_tokens("folder: src"), "src");
        assert_eq!(strip_file_operator_tokens("ext:pdf"), "");

        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let apps = Arc::new(StaticProvider {
            id: "apps", mode: ViewMode::Root, items: vec![item("app:1", "Alpha")], abort_check: false,
        });
        let sys = Arc::new(StaticProvider {
            id: "system_commands", mode: ViewMode::Root, items: vec![item("sys:settings", "Wincast Settings")], abort_check: false,
        });
        let engine = SearchEngine::new(vec![apps, sys], storage);
        engine.update_prefs(|p| {
            p.disabled_providers.insert("apps".into());
            p.disabled_providers.insert("system_commands".into());
        });
        // "apps" is skipped, "system_commands" always remains active for Settings
        assert!(engine.query("Alpha", ViewMode::Root).is_empty());
        assert_eq!(engine.query("Settings", ViewMode::Root)[0].id, "sys:settings");
    }
}
