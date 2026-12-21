//! What model calls cost.
//!
//! A step that reports `cost_usd` is taken at its word. For the rest,
//! cost is worked out from the step's token counts and a price list you
//! keep: dollars per million input and output tokens, per model. The list
//! lives in `prices.json` inside the runs folder.
//!
//! Local models cost nothing per call, so they need no entry. Giving one
//! a price anyway answers "what would this workload cost on a hosted
//! model?" without changing any code.
//!
//! How a priced step's cost is worked out, in full ([`Price::cost`]):
//!
//! ```text
//! cost = ( input_tokens          x input price
//!        + output_tokens         x output price
//!        + cache_read_tokens     x cache read price
//!        + 5-minute cache writes x cache write price
//!        + cache_write_1h_tokens x 1-hour cache write price ) / 1,000,000
//!
//! 5-minute cache writes = cache_write_tokens - cache_write_1h_tokens
//! ```
//!
//! `input_tokens` are the tokens charged at the normal input rate: they
//! do not include tokens read from or written to a prompt cache. A cache
//! price that is not set falls back (1-hour write -> cache write ->
//! input), and the result is marked as an estimate so the screen can say
//! so. Nothing else is applied: no batch discount, no long-prompt or
//! regional surcharge, no per-request fees. A step billed under any of
//! those should report `cost_usd` itself.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::event::StepType;
use crate::store::{Run, Step};

/// Dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Price {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    /// Tokens read from a prompt cache. Not set: charged as input, and
    /// the cost is marked as an estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    /// Tokens written to a prompt cache (the default, short-lived kind).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
    /// Tokens written to a one-hour prompt cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_1h: Option<f64>,
}

/// The token counts of one model call that bear on its cost.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Usage {
    /// Charged at the normal input rate: excludes cache reads and writes.
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    /// All cache writes, the one-hour ones included.
    pub cache_write: f64,
    /// The part of `cache_write` that went to a one-hour cache.
    pub cache_write_1h: f64,
}

impl Usage {
    pub fn of(metrics: &BTreeMap<String, f64>) -> Usage {
        let get = |name: &str| metrics.get(name).copied().unwrap_or(0.0).max(0.0);
        let cache_write = get("cache_write_tokens");
        Usage {
            input: get("input_tokens"),
            output: get("output_tokens"),
            cache_read: get("cache_read_tokens"),
            cache_write: cache_write.max(get("cache_write_1h_tokens")),
            cache_write_1h: get("cache_write_1h_tokens"),
        }
    }

    pub fn total(&self) -> f64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    /// Everything sent to the model, cached or not.
    pub fn all_input(&self) -> f64 {
        self.input + self.cache_read + self.cache_write
    }
}

impl Price {
    pub fn is_zero(&self) -> bool {
        self.input <= 0.0 && self.output <= 0.0
    }

    /// Dollars for one call, and whether a cache price had to be assumed
    /// because the list does not give it. The module comment has the
    /// formula.
    pub fn cost(&self, usage: &Usage) -> (f64, bool) {
        let input = self.input.max(0.0);
        let write_5m_tokens = (usage.cache_write - usage.cache_write_1h).max(0.0);
        let read_price = self.cache_read.unwrap_or(input).max(0.0);
        let write_price = self.cache_write.unwrap_or(input).max(0.0);
        let write_1h_price = self.cache_write_1h.or(self.cache_write).unwrap_or(input).max(0.0);
        let assumed = (usage.cache_read > 0.0 && self.cache_read.is_none())
            || (write_5m_tokens > 0.0 && self.cache_write.is_none())
            || (usage.cache_write_1h > 0.0 && self.cache_write_1h.is_none());
        let millionths = usage.input * input
            + usage.output * self.output.max(0.0)
            + usage.cache_read * read_price
            + write_5m_tokens * write_price
            + usage.cache_write_1h * write_1h_price;
        (millionths / 1_000_000.0, assumed)
    }
}

/// What was typed in an optional price box: empty means "not set".
pub fn parse_optional_price(text: &str) -> Result<Option<f64>, String> {
    let text = text.trim().trim_start_matches('$').trim();
    if text.is_empty() {
        return Ok(None);
    }
    match text.replace(',', "").parse::<f64>() {
        Ok(value) if value.is_finite() && value >= 0.0 => Ok(Some(value)),
        _ => Err(format!("\"{text}\" is not a price")),
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Prices {
    pub by_model: BTreeMap<String, Price>,
}

pub fn file(folder: &Path) -> PathBuf {
    folder.join("prices.json")
}

impl Prices {
    /// Reads the folder's price list. A missing file is an empty list; a
    /// broken one is reported.
    pub fn load(folder: &Path) -> Result<Prices, String> {
        let path = file(folder);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Prices::default()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let by_model: BTreeMap<String, Price> =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Prices { by_model })
    }

    /// Writes the list, leaving out models with no price.
    pub fn save(&self, folder: &Path) -> std::io::Result<()> {
        let kept: BTreeMap<&String, &Price> = self.by_model.iter().filter(|(_, price)| !price.is_zero()).collect();
        let text = serde_json::to_string_pretty(&kept).map_err(std::io::Error::other)?;
        std::fs::write(file(folder), text + "\n")
    }

    /// The price for a model: an entry with exactly that name, or else
    /// the longest entry the name starts with, so "claude-sonnet" also
    /// prices "claude-sonnet-5-5". Case does not matter.
    pub fn for_model(&self, model: &str) -> Option<Price> {
        let wanted = model.trim().to_lowercase();
        self.by_model
            .iter()
            .filter(|(_, price)| !price.is_zero())
            .filter(|(name, _)| wanted.starts_with(&name.trim().to_lowercase()) && !name.trim().is_empty())
            .max_by_key(|(name, _)| name.trim().len())
            .map(|(_, price)| *price)
    }
}

/// What a step cost, and where the number came from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StepCost {
    /// The step said so itself.
    Reported(f64),
    /// Worked out from its tokens and the price list. `assumed` is true
    /// when the step used cached tokens the list has no price for, so
    /// they were charged at a fallback rate and the figure is an estimate.
    Priced { usd: f64, assumed: bool },
    /// A model call with tokens but no price for its model.
    Unpriced,
    /// Not a model call, or one with no token counts: nothing to price.
    Nothing,
}

impl StepCost {
    pub fn usd(self) -> Option<f64> {
        match self {
            StepCost::Reported(usd) | StepCost::Priced { usd, .. } => Some(usd),
            _ => None,
        }
    }
}

pub fn step_cost(step: &Step, run: &Run, prices: &Prices) -> StepCost {
    let metric = |name: &str| step.event.metrics.get(name).copied();
    if let Some(usd) = metric("cost_usd") {
        return StepCost::Reported(usd);
    }
    let usage = Usage::of(&step.event.metrics);
    if step.event.step_type != StepType::Llm || usage.total() <= 0.0 {
        return StepCost::Nothing;
    }
    let model = step.event.model.as_deref().or_else(|| run.attrs.get("model").map(String::as_str));
    match model.and_then(|model| prices.for_model(model)) {
        Some(price) => {
            let (usd, assumed) = price.cost(&usage);
            StepCost::Priced { usd, assumed }
        }
        None => StepCost::Unpriced,
    }
}

/// A run's cost: what it reported plus what the price list adds.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RunCost {
    pub usd: f64,
    /// The part of `usd` worked out from the price list.
    pub priced_usd: f64,
    /// Model calls that had tokens but no price.
    pub unpriced_calls: usize,
    /// Model calls whose cached tokens were charged at a fallback rate,
    /// because the list has no cache price for their model.
    pub assumed_calls: usize,
}

pub fn run_cost(run: &Run, prices: &Prices) -> RunCost {
    // Everything the run reported itself, on steps and on eval cases.
    let mut cost = RunCost { usd: run.totals.cost_usd, ..RunCost::default() };
    for step in &run.steps {
        match step_cost(step, run, prices) {
            StepCost::Priced { usd, assumed } => {
                cost.usd += usd;
                cost.priced_usd += usd;
                cost.assumed_calls += usize::from(assumed);
            }
            StepCost::Unpriced => cost.unpriced_calls += 1,
            StepCost::Reported(_) | StepCost::Nothing => {}
        }
    }
    cost
}

/// Every model named in the runs, for the price editor.
pub fn models_seen<'a>(runs: impl Iterator<Item = &'a Run>) -> Vec<String> {
    let mut models = std::collections::BTreeSet::new();
    for run in runs {
        for step in run.steps.iter().filter(|step| step.event.step_type == StepType::Llm) {
            if let Some(model) = step.event.model.as_ref().or_else(|| run.attrs.get("model")) {
                models.insert(model.clone());
            }
        }
    }
    models.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::parse_line;
    use crate::store::Store;

    fn prices(entries: &[(&str, f64, f64)]) -> Prices {
        Prices {
            by_model: entries
                .iter()
                .map(|(name, input, output)| (name.to_string(), Price { input: *input, output: *output, ..Price::default() }))
                .collect(),
        }
    }

    fn store(lines: &[&str]) -> Store {
        let mut store = Store::default();
        for line in lines {
            store.apply(parse_line(line).unwrap());
        }
        store
    }

    #[test]
    fn matches_exact_names_then_the_longest_prefix() {
        let list = prices(&[("claude-sonnet", 3.0, 15.0), ("claude-sonnet-5-5", 4.0, 20.0), ("gpt", 1.0, 2.0), ("free", 0.0, 0.0)]);
        assert_eq!(list.for_model("claude-sonnet-5-5").unwrap().input, 4.0);
        assert_eq!(list.for_model("Claude-Sonnet-4-latest").unwrap().input, 3.0);
        assert_eq!(list.for_model("gpt-9-mini").unwrap().output, 2.0);
        assert_eq!(list.for_model("qwen3.8:27b"), None);
        assert_eq!(list.for_model("free-model"), None); // a zero price is no price
    }

    #[test]
    fn prices_a_run_from_tokens_and_keeps_reported_costs() {
        let store = store(&[
            r#"{"v":1,"ts":"2026-12-20T10:00:00Z","run":"r","kind":"run.start","run_type":"agent","solution":"s","attrs":{"model":"big-model"}}"#,
            // Priced from the list, by the step's own model.
            r#"{"v":1,"ts":"2026-12-20T10:00:01Z","run":"r","kind":"step","name":"a","step_type":"llm","model":"small-model","duration_ms":1,"metrics":{"input_tokens":1000000,"output_tokens":500000}}"#,
            // No model on the step: the run's model is used.
            r#"{"v":1,"ts":"2026-12-20T10:00:02Z","run":"r","kind":"step","name":"b","step_type":"llm","duration_ms":1,"metrics":{"input_tokens":200000,"output_tokens":0}}"#,
            // Reported by the step: taken as is, not priced again.
            r#"{"v":1,"ts":"2026-12-20T10:00:03Z","run":"r","kind":"step","name":"c","step_type":"llm","model":"small-model","duration_ms":1,"metrics":{"input_tokens":1000000,"cost_usd":0.25}}"#,
            // A model nobody priced.
            r#"{"v":1,"ts":"2026-12-20T10:00:04Z","run":"r","kind":"step","name":"d","step_type":"llm","model":"mystery","duration_ms":1,"metrics":{"input_tokens":10}}"#,
            // Not a model call.
            r#"{"v":1,"ts":"2026-12-20T10:00:05Z","run":"r","kind":"step","name":"e","step_type":"tool","duration_ms":1,"metrics":{"input_tokens":10}}"#,
        ]);
        let run = &store.runs["r"];
        let list = prices(&[("small-model", 1.0, 4.0), ("big-model", 10.0, 30.0)]);
        let costs: Vec<StepCost> = run.steps.iter().map(|step| step_cost(step, run, &list)).collect();
        let priced = |usd| StepCost::Priced { usd, assumed: false };
        assert_eq!(costs, [priced(3.0), priced(2.0), StepCost::Reported(0.25), StepCost::Unpriced, StepCost::Nothing]);
        let cost = run_cost(run, &list);
        assert!((cost.usd - 5.25).abs() < 1e-9);
        assert!((cost.priced_usd - 5.0).abs() < 1e-9);
        assert_eq!(cost.unpriced_calls, 1);
        assert_eq!(run_cost(run, &Prices::default()), RunCost { usd: 0.25, priced_usd: 0.0, unpriced_calls: 3, assumed_calls: 0 });
        assert_eq!(models_seen(store.runs.values()), ["big-model", "mystery", "small-model"]);
    }

    #[test]
    fn cached_tokens_are_charged_at_their_own_prices() {
        // 1M of each kind, so the dollars are the prices themselves.
        let metrics: BTreeMap<String, f64> = [
            ("input_tokens", 1e6),
            ("output_tokens", 1e6),
            ("cache_read_tokens", 1e6),
            ("cache_write_tokens", 3e6), // 2M five-minute + 1M one-hour
            ("cache_write_1h_tokens", 1e6),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect();
        let usage = Usage::of(&metrics);
        assert_eq!(usage.all_input(), 5e6);

        let full = Price { input: 3.0, output: 15.0, cache_read: Some(0.3), cache_write: Some(3.75), cache_write_1h: Some(6.0) };
        let (usd, assumed) = full.cost(&usage);
        assert!((usd - (3.0 + 15.0 + 0.3 + 2.0 * 3.75 + 6.0)).abs() < 1e-9);
        assert!(!assumed);

        // No cache prices: everything cached is charged as input, and flagged.
        let bare = Price { input: 3.0, output: 15.0, ..Price::default() };
        let (usd, assumed) = bare.cost(&usage);
        assert!((usd - (3.0 + 15.0 + 3.0 + 2.0 * 3.0 + 3.0)).abs() < 1e-9);
        assert!(assumed);

        // A one-hour write with only the ordinary write price set uses that, still flagged.
        let partial = Price { cache_read: Some(0.3), cache_write: Some(3.75), ..bare };
        let (usd, assumed) = partial.cost(&usage);
        assert!((usd - (3.0 + 15.0 + 0.3 + 2.0 * 3.75 + 3.75)).abs() < 1e-9);
        assert!(assumed);

        // No cached tokens: nothing to assume, whatever the list lacks.
        let plain = Usage { input: 1e6, output: 1e6, ..Usage::default() };
        assert_eq!(bare.cost(&plain), (18.0, false));
        // A free cache read is a price, not a missing one.
        let free_reads = Price { cache_read: Some(0.0), ..bare };
        let reads = Usage { cache_read: 1e6, ..Usage::default() };
        assert_eq!(free_reads.cost(&reads), (0.0, false));
    }

    #[test]
    fn a_step_with_only_cached_input_is_still_priced_and_flagged() {
        let store = store(&[
            r#"{"v":1,"ts":"2026-12-20T10:00:00Z","run":"r","kind":"run.start","run_type":"agent","solution":"s"}"#,
            r#"{"v":1,"ts":"2026-12-20T10:00:01Z","run":"r","kind":"step","name":"a","step_type":"llm","model":"m","duration_ms":1,"metrics":{"cache_read_tokens":2000000}}"#,
        ]);
        let run = &store.runs["r"];
        let list = prices(&[("m", 2.0, 8.0)]);
        assert_eq!(step_cost(&run.steps[0], run, &list), StepCost::Priced { usd: 4.0, assumed: true });
        assert_eq!(run_cost(run, &list).assumed_calls, 1);
    }

    #[test]
    fn optional_prices_from_text() {
        assert_eq!(parse_optional_price("  "), Ok(None));
        assert_eq!(parse_optional_price("0.30"), Ok(Some(0.3)));
        assert_eq!(parse_optional_price("$3.75"), Ok(Some(3.75)));
        assert_eq!(parse_optional_price("0"), Ok(Some(0.0)));
        assert!(parse_optional_price("-1").is_err());
        assert!(parse_optional_price("cheap").is_err());
    }

    #[test]
    fn cache_prices_survive_a_save_and_old_files_still_load() {
        let folder = std::env::temp_dir().join(format!("runboard-cache-prices-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut list = prices(&[("plain", 1.0, 2.0)]);
        list.by_model.insert("cached".into(), Price { input: 3.0, output: 15.0, cache_read: Some(0.3), cache_write: Some(3.75), cache_write_1h: None });
        list.save(&folder).unwrap();
        let text = std::fs::read_to_string(file(&folder)).unwrap();
        assert!(!text.contains("cache_write_1h")); // unset prices are left out of the file
        assert_eq!(Prices::load(&folder).unwrap(), list);
        // A file from before cache prices existed.
        std::fs::write(file(&folder), r#"{"old": {"input": 1.0, "output": 2.0}}"#).unwrap();
        assert_eq!(Prices::load(&folder).unwrap().by_model["old"].cache_read, None);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn saves_and_loads_leaving_out_empty_entries() {
        let folder = std::env::temp_dir().join(format!("runboard-prices-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(Prices::load(&folder).unwrap(), Prices::default());
        let list = prices(&[("a", 3.0, 15.0), ("b", 0.0, 0.0)]);
        list.save(&folder).unwrap();
        assert_eq!(Prices::load(&folder).unwrap(), prices(&[("a", 3.0, 15.0)]));
        std::fs::write(file(&folder), "{not json").unwrap();
        assert!(Prices::load(&folder).is_err());
        let _ = std::fs::remove_dir_all(folder);
    }
}
