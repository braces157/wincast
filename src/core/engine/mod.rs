mod ranking;
mod routing;
#[cfg(test)]
mod tests;
mod worker;

use ranking::rank_results;
use routing::{is_provider_disabled, strip_ascii_prefix_ci};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
pub use worker::{QueryRequest, QueryResponse, QueryWorker};

use crate::core::storage::{Storage, frecency_identity, now_epoch_secs};
use crate::core::types::{
    ExecEnv, ExecOutcome, PreviewContent, QueryContext, ResultItem, SearchPrefs, ViewMode,
};
use crate::providers::Provider;
use anyhow::Result;

pub const MAX_RESULTS: usize = 50;
const FRECENCY_CACHE_TTL_SECS: i64 = 5;

struct FrecencyCache {
    now_epoch: i64,
    loaded_at: i64,
    scores: Arc<HashMap<String, f64>>,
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
            hide_favorites_in_root,
            aliases,
            plugins,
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
        let (mode, query) = self.route_query(raw_query, &mode);
        self.query_routed(raw_query, mode, query, generation, now_epoch)
    }

    fn query_routed(
        &self,
        raw_query: &str,
        mode: ViewMode,
        query: String,
        generation: u64,
        now_epoch: i64,
    ) -> Option<(Vec<ResultItem>, usize, usize)> {
        if matches!(mode, ViewMode::Settings) {
            return Some((Vec::new(), 0, 0));
        }
        let mut ctx = QueryContext {
            raw_query: raw_query.to_string(),
            query,
            mode,
            generation,
            cancel_gen: Arc::clone(&self.cancel_gen),
            prefs: self.prefs(),
        };
        if ctx.is_cancelled() {
            return None;
        }

        let mut target_provider = None;
        if ctx.mode.is_root() {
            let trimmed_raw = raw_query.trim_start();
            for p in &self.providers {
                if is_provider_disabled(p.id(), &ctx.prefs.disabled_providers) {
                    continue;
                }
                if let Some(rest) = p
                    .prefix()
                    .and_then(|pfx| strip_ascii_prefix_ci(trimmed_raw, pfx))
                {
                    target_provider = Some(p.id());
                    ctx.query = rest.trim().to_owned();
                    break;
                }
            }
        }

        let mut items = Vec::new();
        for provider in &self.providers {
            if ctx.is_cancelled() {
                return None;
            }
            if ctx.mode.is_root()
                && is_provider_disabled(provider.id(), &ctx.prefs.disabled_providers)
            {
                continue;
            }
            let selected = match target_provider {
                Some(id) => provider.id() == id,
                None => provider.supports_mode(&ctx.mode),
            };
            if selected {
                items.extend(provider.query(&ctx));
            }
        }
        if ctx.is_cancelled() {
            return None;
        }

        let frecency = if items.is_empty() || matches!(ctx.mode, ViewMode::SmartPaste) {
            None
        } else {
            Some(self.frecency_scores(now_epoch))
        };
        let empty_frecency = HashMap::new();
        rank_results(items, frecency.as_deref().unwrap_or(&empty_frecency), &ctx)
    }

    pub fn execute(
        &self,
        provider_id: &str,
        item_id: &str,
        action_id: &str,
        env: &ExecEnv,
    ) -> Result<ExecOutcome> {
        // Global hotkeys and stale search results can outlive a plugin setting change.
        if provider_id == crate::plugins::PROVIDER_ID && action_id != "plugin_settings" {
            let enabled = self.prefs.read().unwrap_or_else(|e| e.into_inner()).plugins;
            if !crate::plugins::item_index(item_id).is_some_and(|i| enabled.contains(i)) {
                anyhow::bail!("This plugin is disabled or unavailable");
            }
        }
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
