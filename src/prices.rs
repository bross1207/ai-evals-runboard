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
}

impl Price {
    pub fn is_zero(&self) -> bool {
        self.input <= 0.0 && self.output <= 0.0
    }

    pub fn cost(&self, input_tokens: f64, output_tokens: f64) -> f64 {
        (input_tokens * self.input.max(0.0) + output_tokens * self.output.max(0.0)) / 1_000_000.0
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
    /// Worked out from its tokens and the price list.
    Priced(f64),
    /// A model call with tokens but no price for its model.
    Unpriced,
    /// Not a model call, or one with no token counts: nothing to price.
    Nothing,
}

impl StepCost {
    pub fn usd(self) -> Option<f64> {
        match self {
            StepCost::Reported(usd) | StepCost::Priced(usd) => Some(usd),
            _ => None,
        }
    }
}

pub fn step_cost(step: &Step, run: &Run, prices: &Prices) -> StepCost {
    let metric = |name: &str| step.event.metrics.get(name).copied();
    if let Some(usd) = metric("cost_usd") {
        return StepCost::Reported(usd);
    }
    let (input, output) = (metric("input_tokens").unwrap_or(0.0), metric("output_tokens").unwrap_or(0.0));
    if step.event.step_type != StepType::Llm || input + output <= 0.0 {
        return StepCost::Nothing;
    }
    let model = step.event.model.as_deref().or_else(|| run.attrs.get("model").map(String::as_str));
    match model.and_then(|model| prices.for_model(model)) {
        Some(price) => StepCost::Priced(price.cost(input, output)),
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
}

pub fn run_cost(run: &Run, prices: &Prices) -> RunCost {
    // Everything the run reported itself, on steps and on eval cases.
    let mut cost = RunCost { usd: run.totals.cost_usd, ..RunCost::default() };
    for step in &run.steps {
        match step_cost(step, run, prices) {
            StepCost::Priced(usd) => {
                cost.usd += usd;
                cost.priced_usd += usd;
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
        Prices { by_model: entries.iter().map(|(name, input, output)| (name.to_string(), Price { input: *input, output: *output })).collect() }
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
        assert_eq!(costs, [StepCost::Priced(3.0), StepCost::Priced(2.0), StepCost::Reported(0.25), StepCost::Unpriced, StepCost::Nothing]);
        let cost = run_cost(run, &list);
        assert!((cost.usd - 5.25).abs() < 1e-9);
        assert!((cost.priced_usd - 5.0).abs() < 1e-9);
        assert_eq!(cost.unpriced_calls, 1);
        assert_eq!(run_cost(run, &Prices::default()), RunCost { usd: 0.25, priced_usd: 0.0, unpriced_calls: 3 });
        assert_eq!(models_seen(store.runs.values()), ["big-model", "mystery", "small-model"]);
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
