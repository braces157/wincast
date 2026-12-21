mod ai;
mod catalog;
mod snapshot;
#[cfg(test)]
mod tests;
mod transforms;
mod translate;

use crate::core::types::{ExecEnv, ExecOutcome, QueryContext, ResultItem, ViewMode};
use crate::extensions::ai_chat::AiConfig;
use crate::providers::Provider;
use anyhow::{Result, anyhow};
use std::sync::{Arc, RwLock};

use ai::run_ai_transform_blocking;
pub use ai::sanitize_ai_paste_output;
pub use snapshot::MAX_SMART_PASTE_SOURCE_BYTES;
use snapshot::SourceSnapshot;
use transforms::transform;
pub use transforms::{
    DetectedScript, clean_plain_text, detect_script, join_single_line, strip_tracking_params,
};
pub use translate::{
    TranslationResult, clear_translation_cache, language_display_name, lookup_cached_translation,
    parse_gtx_response, translate_to_english_cached,
};
pub const ITEM_TRANSLATE_FAST: &str = "sp:translate_fast";
pub const ITEM_TRANSLATE_AI: &str = "sp:translate_ai";
pub const ITEM_CLEAN_TEXT: &str = "sp:clean";
pub const ITEM_SINGLE_LINE: &str = "sp:single_line";
pub const ITEM_CLEAN_URL: &str = "sp:clean_url";
pub const ITEM_FIX_GRAMMAR: &str = "sp:grammar";
pub const ITEM_SUMMARIZE: &str = "sp:summarize";

pub struct SmartPasteProvider {
    ai_config: Arc<RwLock<AiConfig>>,
    last_source: RwLock<Option<(u64, SourceSnapshot)>>,
}

impl SmartPasteProvider {
    pub fn new(ai_config: Arc<RwLock<AiConfig>>) -> Self {
        Self {
            ai_config,
            last_source: RwLock::new(None),
        }
    }

    fn current_ai_config(&self) -> AiConfig {
        self.ai_config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn query_with_clipboard(
        &self,
        ctx: &QueryContext,
        read: impl FnOnce() -> Option<String>,
    ) -> Vec<ResultItem> {
        if !self.supports_mode(&ctx.mode) || ctx.is_cancelled() {
            return Vec::new();
        }
        let from_clipboard = ctx.query.trim().is_empty();
        let snapshot = if !from_clipboard {
            SourceSnapshot::capture(&ctx.query)
        } else if ctx.prefs.clipboard_enabled {
            SourceSnapshot::capture(&read().unwrap_or_default())
        } else {
            SourceSnapshot::Empty
        };
        let items = self.build_catalog(&snapshot, from_clipboard);
        let mut last = self.last_source.write().unwrap_or_else(|e| e.into_inner());
        if ctx.is_cancelled()
            || last
                .as_ref()
                .is_some_and(|(generation, _)| *generation > ctx.generation)
        {
            return Vec::new();
        }
        *last = Some((ctx.generation, snapshot));
        items
    }
}

impl Provider for SmartPasteProvider {
    fn id(&self) -> &'static str {
        "smart_paste"
    }

    fn prefix(&self) -> Option<&'static str> {
        Some("sp ")
    }

    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(mode, ViewMode::SmartPaste)
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        self.query_with_clipboard(ctx, crate::platform::paste::read_clipboard_text)
    }

    fn execute(&self, item_id: &str, action_id: &str, env: &ExecEnv) -> Result<ExecOutcome> {
        // Direct callers may provide an explicit source before the first query.
        // Once queried, even an empty or oversized snapshot is authoritative.
        let snapshot = self
            .last_source
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(_, source)| source.clone())
            .unwrap_or_else(|| {
                SourceSnapshot::capture(env.clipboard_text.as_deref().unwrap_or_default())
            });
        let source = match snapshot {
            SourceSnapshot::Empty => {
                return Ok(ExecOutcome::Toast(
                    "Nothing to transform — paste text or copy something first".into(),
                ));
            }
            SourceSnapshot::Oversized { .. } => {
                return Err(anyhow!(
                    "Text exceeds the 256 KiB Smart Paste limit; shorten it or use Clean Plain Text from Clipboard History"
                ));
            }
            SourceSnapshot::Ready { text } => text,
        };

        let transformed = transform(
            item_id,
            &source,
            translate_to_english_cached,
            |prompt, text| run_ai_transform_blocking(&self.current_ai_config(), prompt, text),
        )?;

        if action_id == "copy" {
            return Ok(ExecOutcome::CopyAndToast {
                text: transformed,
                toast: "Copied transformed text".into(),
            });
        }
        Ok(ExecOutcome::PasteText(transformed))
    }
}
