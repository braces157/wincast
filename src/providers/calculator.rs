use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde::Deserialize;

use crate::core::storage::{Storage, now_epoch_secs};
use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext, ResultItem,
    ViewMode,
};
use crate::providers::Provider;

/// Unoptimized builds need several times longer for the same expression.
const EVAL_DEADLINE: Duration =
    Duration::from_millis(if cfg!(debug_assertions) { 150 } else { 15 });
const CURRENCY_TTL_SECS: i64 = 86_400;
const CURRENCY_CACHE_TTL: Duration = Duration::from_secs(60);
const CURRENCY_RETRY_BACKOFF: Duration = Duration::from_secs(60);
const CURRENCY_API_URL: &str = "https://open.er-api.com/v6/latest/USD";
const SUPPORTED_CURRENCY_CODES: &[&str] = &[
    "USD", "EUR", "GBP", "JPY", "VND", "CAD", "AUD", "CHF", "CNY", "KRW", "SGD", "HKD", "INR",
    "THB", "TWD", "MYR", "IDR", "PHP", "NZD", "SEK", "NOK", "DKK", "PLN", "BRL", "MXN", "ZAR",
    "AED", "SAR", "TRY", "BTC", "ETH",
];

struct DeadlineInterrupt {
    deadline: Instant,
}

impl fend_core::Interrupt for DeadlineInterrupt {
    fn should_interrupt(&self) -> bool {
        Instant::now() >= self.deadline
    }
}

pub struct CalculatorProvider {
    storage: Arc<Mutex<Storage>>,
    refreshing_currency: Arc<AtomicBool>,
    next_retry_at: Arc<Mutex<Option<Instant>>>,
    rates_cache: Arc<Mutex<Option<CachedRates>>>,
}

struct CachedRates {
    loaded_at: Instant,
    rates: Arc<HashMap<String, f64>>,
    stale: bool,
}

struct InFlightGuard {
    flag: Arc<AtomicBool>,
}

impl InFlightGuard {
    fn try_acquire(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self {
                flag: Arc::clone(flag),
            })
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

impl CalculatorProvider {
    pub fn new(storage: Arc<Mutex<Storage>>) -> Self {
        Self {
            storage,
            refreshing_currency: Arc::new(AtomicBool::new(false)),
            next_retry_at: Arc::new(Mutex::new(None)),
            rates_cache: Arc::new(Mutex::new(None)),
        }
    }

    pub fn evaluate(&self, input: &str) -> Option<(String, String)> {
        self.evaluate_with_live_currency(input, None)
    }

    pub fn evaluate_with_live_currency(
        &self,
        input: &str,
        live_override: Option<bool>,
    ) -> Option<(String, String)> {
        let trimmed = input.trim();
        if trimmed.len() < 2 || trimmed.len() > 256 {
            return None;
        }
        if let Some(conv) = parse_currency_query(trimmed) {
            return self.evaluate_currency(trimmed, conv, live_override);
        }
        if !looks_like_expression(trimmed) {
            return None;
        }
        let result = evaluate_math_bounded(trimmed, EVAL_DEADLINE)?;
        if result.eq_ignore_ascii_case(trimmed) {
            return None;
        }
        Some((result, format!("{trimmed} =")))
    }

    fn evaluate_currency(
        &self,
        raw: &str,
        req: CurrencyQuery,
        live_override: Option<bool>,
    ) -> Option<(String, String)> {
        let live_enabled = match live_override {
            Some(live) => live,
            None => {
                let guard = self.storage.lock().ok()?;
                guard
                    .get_setting("enable_live_currency_rates")
                    .ok()
                    .flatten()
                    .map(|v| v.eq_ignore_ascii_case("true"))
                    .unwrap_or(true)
            }
        };
        let (rates, stale) = self.load_cached_rates()?;

        if live_enabled && stale {
            self.trigger_currency_refresh();
        }

        let from_rate = *rates.get(&req.from)?;
        let to_rate = *rates.get(&req.to)?;
        if !from_rate.is_finite() || !to_rate.is_finite() || from_rate <= 0.0 || to_rate <= 0.0 {
            return None;
        }
        let converted = req.amount / from_rate * to_rate;
        if !converted.is_finite() {
            return None;
        }
        let formatted = format_currency(converted, &req.to);
        Some((formatted, raw.to_string()))
    }

    fn load_cached_rates(&self) -> Option<(Arc<HashMap<String, f64>>, bool)> {
        if let Ok(guard) = self.rates_cache.lock()
            && let Some(cached) = guard.as_ref()
            && cached.loaded_at.elapsed() < CURRENCY_CACHE_TTL
        {
            return Some((Arc::clone(&cached.rates), cached.stale));
        }

        let rows = {
            let guard = self.storage.lock().ok()?;
            guard.get_currency_rates().ok().unwrap_or_default()
        };
        let now = now_epoch_secs();
        let stale = rows
            .iter()
            .map(|r| r.updated_at)
            .max()
            .is_none_or(|ts| now.saturating_sub(ts) >= CURRENCY_TTL_SECS);
        let mut map = HashMap::with_capacity(rows.len() + 1);
        map.insert("USD".to_string(), 1.0_f64);
        for row in rows {
            let code = row.code.to_ascii_uppercase();
            if is_currency_code(&code) {
                map.insert(code, row.rate_per_usd);
            }
        }
        let rates = Arc::new(map);
        if let Ok(mut guard) = self.rates_cache.lock() {
            *guard = Some(CachedRates {
                loaded_at: Instant::now(),
                rates: Arc::clone(&rates),
                stale,
            });
        }
        Some((rates, stale))
    }

    fn retry_backoff_active(&self) -> bool {
        let guard = self.next_retry_at.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().is_some_and(|until| Instant::now() < *until)
    }

    fn trigger_currency_refresh(&self) {
        let Some(in_flight) = InFlightGuard::try_acquire(&self.refreshing_currency) else {
            return;
        };
        if self.retry_backoff_active() {
            return;
        }

        let storage = Arc::clone(&self.storage);
        let retry_for_thread = Arc::clone(&self.next_retry_at);
        let rates_cache = Arc::clone(&self.rates_cache);
        let spawn = std::thread::Builder::new()
            .name("wincast-fx".into())
            .spawn(move || {
                let _in_flight = in_flight;
                let outcome = fetch_and_store_rates(&storage);
                let mut retry = retry_for_thread.lock().unwrap_or_else(|e| e.into_inner());
                match outcome {
                    Ok(()) => {
                        *retry = None;
                        drop(retry);
                        if let Ok(mut cache) = rates_cache.lock() {
                            *cache = None;
                        }
                    }
                    Err(_) => {
                        *retry = Some(Instant::now() + CURRENCY_RETRY_BACKOFF);
                    }
                }
            });
        if spawn.is_err() {
            let mut retry = self.next_retry_at.lock().unwrap_or_else(|e| e.into_inner());
            *retry = Some(Instant::now() + CURRENCY_RETRY_BACKOFF);
        }
    }
}

impl Provider for CalculatorProvider {
    fn id(&self) -> &'static str {
        "calculator"
    }

    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(mode, ViewMode::Root)
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if !matches!(ctx.mode, ViewMode::Root) || ctx.is_cancelled() {
            return Vec::new();
        }
        let Some((value, subtitle)) = self
            .evaluate_with_live_currency(&ctx.query, Some(ctx.prefs.enable_live_currency_rates))
        else {
            return Vec::new();
        };

        vec![ResultItem {
            id: format!("calc:{value}"),
            provider_id: self.id(),
            title: value,
            subtitle,
            badge: "Calculator".into(),
            icon: IconSource::Symbol("calculator".into()),
            score: 10_000,
            preview: PreviewContent::None,
            actions: vec![
                ActionItem::new("copy", "Copy Result", "Enter"),
                ActionItem::new("paste", "Paste Result", "Ctrl+Enter"),
            ],
            keywords: vec!["calc".into(), "math".into()],
        }]
    }

    fn execute(&self, item_id: &str, action_id: &str, _env: &ExecEnv) -> Result<ExecOutcome> {
        let value = item_id
            .strip_prefix("calc:")
            .ok_or_else(|| anyhow!("Invalid calculator item id"))?
            .to_string();
        match action_id {
            "" | "copy" => Ok(ExecOutcome::CopyAndToast {
                toast: format!("Copied {value}"),
                text: value,
            }),
            "paste" => Ok(ExecOutcome::PasteText(value)),
            other => Err(anyhow!("Unknown calculator action: {other}")),
        }
    }
}

pub fn evaluate_math_bounded(input: &str, budget: Duration) -> Option<String> {
    let mut ctx = fend_core::Context::new();
    let interrupt = DeadlineInterrupt {
        deadline: Instant::now() + budget,
    };
    let out = fend_core::evaluate_with_interrupt(input, &mut ctx, &interrupt).ok()?;
    let result = out.get_main_result().trim().to_string();
    if result.is_empty() || result.len() > 256 {
        return None;
    }
    Some(result)
}

#[derive(Debug, Clone, PartialEq)]
struct CurrencyQuery {
    amount: f64,
    from: String,
    to: String,
}

fn parse_currency_query(input: &str) -> Option<CurrencyQuery> {
    let mut tokens = input.split_whitespace();
    let amount: f64 = tokens.next()?.replace(',', "").parse().ok()?;
    let from = tokens.next()?.to_ascii_uppercase();
    let prep = tokens.next()?;
    let to = tokens.next()?.to_ascii_uppercase();
    if tokens.next().is_some() || !amount.is_finite() {
        return None;
    }
    if !prep.eq_ignore_ascii_case("to") && !prep.eq_ignore_ascii_case("in") {
        return None;
    }
    if !is_currency_code(&from) || !is_currency_code(&to) {
        return None;
    }
    Some(CurrencyQuery { amount, from, to })
}

fn is_currency_code(code: &str) -> bool {
    code.len() == 3 && SUPPORTED_CURRENCY_CODES.contains(&code)
}

fn format_currency(amount: f64, code: &str) -> String {
    let rounded = if matches!(code, "VND" | "JPY" | "KRW" | "IDR") {
        format!("{:.0}", amount)
    } else {
        format!("{:.2}", amount)
    };
    format!("{rounded} {code}")
}

fn looks_like_expression(s: &str) -> bool {
    let has_superscript = s.chars().any(|c| matches!(c, '²' | '³'));
    let has_digit = s.bytes().any(|b| b.is_ascii_digit()) || has_superscript;
    if !has_digit {
        return false;
    }
    let has_op = s.bytes().any(|b| {
        matches!(
            b,
            b'+' | b'-' | b'*' | b'/' | b'^' | b'%' | b'(' | b')' | b'!'
        )
    });
    if has_op || has_superscript {
        return true;
    }
    if has_scientific_notation(s) {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    lower.starts_with("0x")
        || lower.starts_with("0b")
        || lower.starts_with("0o")
        || lower.contains(" in ")
        || lower.contains(" to ")
        || lower.contains(" as ")
}

fn has_scientific_notation(s: &str) -> bool {
    let bytes = s.as_bytes();
    for idx in 0..bytes.len().saturating_sub(1) {
        if !bytes[idx].is_ascii_digit() || !matches!(bytes[idx + 1], b'e' | b'E') {
            continue;
        }
        let mut exponent_idx = idx + 2;
        if exponent_idx < bytes.len() && matches!(bytes[exponent_idx], b'+' | b'-') {
            exponent_idx += 1;
        }
        if exponent_idx < bytes.len() && bytes[exponent_idx].is_ascii_digit() {
            return true;
        }
    }
    false
}

#[derive(Deserialize)]
struct FxResponse {
    rates: HashMap<String, f64>,
}

fn fetch_and_store_rates(storage: &Arc<Mutex<Storage>>) -> Result<()> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .build();
    let agent: ureq::Agent = config.into();
    let mut resp = agent.get(CURRENCY_API_URL).call()?;
    let parsed: FxResponse = resp.body_mut().read_json()?;
    let now = now_epoch_secs();
    let batch: Vec<(String, f64)> = parsed
        .rates
        .into_iter()
        .filter_map(|(code, rate)| {
            let code = code.to_ascii_uppercase();
            if is_currency_code(&code) && rate.is_finite() && rate > 0.0 {
                Some((code, rate))
            } else {
                None
            }
        })
        .collect();
    let refs: Vec<(&str, f64)> = batch.iter().map(|(c, r)| (c.as_str(), *r)).collect();
    let guard = storage.lock().map_err(|_| anyhow!("storage poisoned"))?;
    guard.upsert_currency_rates_batch(&refs, now)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_provider() -> CalculatorProvider {
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        CalculatorProvider::new(storage)
    }

    #[test]
    fn evaluates_basic_math() {
        let calc = test_provider();
        let (res, _) = calc.evaluate("128 * 1.15").expect("math result");
        assert_eq!(res, "147.2");
    }

    #[test]
    fn evaluates_unit_conversion() {
        let calc = test_provider();
        let (res, _) = calc.evaluate("100 km in miles").expect("unit result");
        assert!(
            res.contains("62.13") && res.contains("miles"),
            "expected ~62.13 miles, got: {res}"
        );
    }

    #[test]
    fn evaluates_hex_and_binary() {
        let calc = test_provider();
        let (dec, _) = calc.evaluate("0xff to dec").expect("hex to dec");
        assert_eq!(dec, "255");
        let (bin, _) = calc.evaluate("255 to binary").expect("dec to bin");
        assert!(
            bin == "11111111" || bin == "0b11111111",
            "expected binary 255, got: {bin}"
        );
    }

    #[test]
    fn evaluates_currency_offline_cache_without_network() {
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        {
            let guard = storage.lock().unwrap();
            let now = now_epoch_secs();
            guard.upsert_currency_rate("USD", 1.0, now).unwrap();
            guard.upsert_currency_rate("VND", 25_000.0, now).unwrap();
            guard.upsert_currency_rate("EUR", 0.8, now).unwrap();
        }
        let calc = CalculatorProvider::new(storage);
        let (vnd, _) = calc.evaluate("50 usd to vnd").expect("usd->vnd");
        assert_eq!(vnd, "1250000 VND");
        let (usd, _) = calc.evaluate("100 eur in usd").expect("eur->usd");
        assert_eq!(usd, "125.00 USD");
    }

    #[test]
    fn huge_exponent_aborts_under_25ms_without_panicking() {
        let start = Instant::now();
        let out = evaluate_math_bounded("999999^999999", Duration::from_millis(15));
        let elapsed = start.elapsed();
        assert!(
            out.is_none(),
            "expected abort on huge exponent, got {out:?}"
        );
        assert!(
            elapsed < Duration::from_millis(25),
            "abort took too long: {elapsed:?}"
        );
    }

    #[test]
    fn currency_queries_require_exactly_one_supported_pair_and_a_finite_amount() {
        let parsed = parse_currency_query(" 1,250.25  usd IN Eur ").unwrap();
        assert_eq!(parsed.amount, 1250.25);
        assert_eq!((parsed.from.as_str(), parsed.to.as_str()), ("USD", "EUR"));
        for invalid in [
            "1 USD to",
            "1 USD to EUR extra",
            "1 USD for EUR",
            "NaN USD to EUR",
            "1 XYZ to USD",
        ] {
            assert!(parse_currency_query(invalid).is_none());
        }
    }
}
