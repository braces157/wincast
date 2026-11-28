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

const EVAL_DEADLINE: Duration = Duration::from_millis(15);
const CURRENCY_TTL_SECS: i64 = 86_400;
const CURRENCY_API_URL: &str = "https://open.er-api.com/v6/latest/USD";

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
}

impl CalculatorProvider {
    pub fn new(storage: Arc<Mutex<Storage>>) -> Self {
        Self {
            storage,
            refreshing_currency: Arc::new(AtomicBool::new(false)),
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
        let (rates, live_enabled, stale) = {
            let guard = self.storage.lock().ok()?;
            let live = live_override.unwrap_or_else(|| {
                guard
                    .get_setting("enable_live_currency_rates")
                    .ok()
                    .flatten()
                    .map(|v| v.eq_ignore_ascii_case("true"))
                    .unwrap_or(true)
            });
            let rows = guard.get_currency_rates().ok().unwrap_or_default();
            let now = now_epoch_secs();
            let stale = rows.is_empty()
                || rows
                    .iter()
                    .map(|r| r.updated_at)
                    .max()
                    .map(|ts| now - ts >= CURRENCY_TTL_SECS)
                    .unwrap_or(true);
            let mut map = HashMap::with_capacity(rows.len() + 1);
            map.insert("USD".to_string(), 1.0_f64);
            for r in rows {
                map.insert(r.code.to_uppercase(), r.rate_per_usd);
            }
            (map, live, stale)
        };

        if live_enabled && stale {
            self.trigger_currency_refresh();
        }

        let from_rate = *rates.get(&req.from)?;
        let to_rate = *rates.get(&req.to)?;
        if from_rate <= 0.0 || to_rate <= 0.0 {
            return None;
        }
        let converted = req.amount / from_rate * to_rate;
        let formatted = format_currency(converted, &req.to);
        Some((formatted, format!("{raw} (cached rate)")))
    }

    fn trigger_currency_refresh(&self) {
        if self
            .refreshing_currency
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let storage = Arc::clone(&self.storage);
        let flag = Arc::clone(&self.refreshing_currency);
        std::thread::Builder::new()
            .name("wincast-fx".into())
            .spawn(move || {
                let _ = fetch_and_store_rates(&storage);
                flag.store(false, Ordering::Release);
            })
            .ok();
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
        let Some((value, subtitle)) =
            self.evaluate_with_live_currency(&ctx.query, Some(ctx.prefs.enable_live_currency_rates))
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
    let tokens: Vec<&str> = input.split_whitespace().collect();
    if tokens.len() != 4 {
        return None;
    }
    let amount: f64 = tokens[0].replace(',', "").parse().ok()?;
    if !amount.is_finite() {
        return None;
    }
    let prep = tokens[2].to_ascii_lowercase();
    if prep != "to" && prep != "in" {
        return None;
    }
    let from = tokens[1].to_ascii_uppercase();
    let to = tokens[3].to_ascii_uppercase();
    if !is_currency_code(&from) || !is_currency_code(&to) {
        return None;
    }
    Some(CurrencyQuery { amount, from, to })
}

fn is_currency_code(code: &str) -> bool {
    const CODES: &[&str] = &[
        "USD", "EUR", "GBP", "JPY", "VND", "CAD", "AUD", "CHF", "CNY", "KRW", "SGD", "HKD", "INR",
        "THB", "TWD", "MYR", "IDR", "PHP", "NZD", "SEK", "NOK", "DKK", "PLN", "BRL", "MXN", "ZAR",
        "AED", "SAR", "TRY", "BTC", "ETH",
    ];
    code.len() == 3 && CODES.contains(&code)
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
    let has_digit = s.bytes().any(|b| b.is_ascii_digit());
    if !has_digit {
        return false;
    }
    let has_op = s
        .bytes()
        .any(|b| matches!(b, b'+' | b'-' | b'*' | b'/' | b'^' | b'%' | b'(' | b')'));
    if has_op {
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
    let guard = storage.lock().map_err(|_| anyhow!("storage poisoned"))?;
    for (code, rate) in parsed.rates {
        if rate.is_finite() && rate > 0.0 {
            let _ = guard.upsert_currency_rate(&code, rate, now);
        }
    }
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
        let out = evaluate_math_bounded("999999^999999", EVAL_DEADLINE);
        let elapsed = start.elapsed();
        assert!(out.is_none(), "expected abort on huge exponent, got {out:?}");
        assert!(
            elapsed < Duration::from_millis(25),
            "abort took too long: {elapsed:?}"
        );
    }
}
