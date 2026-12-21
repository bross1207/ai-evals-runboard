//! Roll-ups across runs for the Trends tab: how many runs, how they came
//! out, how long they took and what they cost, per hour or per day, plus
//! eval pass rates over time. No UI code here.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Local, NaiveDateTime, Timelike};

use crate::event::{Level, Rating, RunType, StepType};
use crate::prices::{self, Prices};
use crate::store::Run;

/// How far back to look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    Day,
    Week,
    Month,
    All,
}

impl Range {
    pub const ALL: [Range; 4] = [Range::Day, Range::Week, Range::Month, Range::All];

    pub fn label(self) -> &'static str {
        match self {
            Range::Day => "24 hours",
            Range::Week => "7 days",
            Range::Month => "30 days",
            Range::All => "All",
        }
    }

    fn hours(self) -> Option<i64> {
        match self {
            Range::Day => Some(24),
            Range::Week => Some(24 * 7),
            Range::Month => Some(24 * 30),
            Range::All => None,
        }
    }
}

/// Width of one bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grain {
    Hour,
    Day,
}

impl Grain {
    fn seconds(self) -> i64 {
        match self {
            Grain::Hour => 3600,
            Grain::Day => 86_400,
        }
    }

    /// The start of the hour or day containing `time`.
    fn floor(self, time: NaiveDateTime) -> NaiveDateTime {
        let day = time.date().and_hms_opt(0, 0, 0).expect("midnight exists");
        match self {
            Grain::Day => day,
            Grain::Hour => day + Duration::hours(time.hour() as i64),
        }
    }

    /// Axis label for a bucket starting at `start`.
    pub fn label(self, start: NaiveDateTime) -> String {
        match self {
            Grain::Hour => start.format("%H:%M").to_string(),
            Grain::Day => start.format("%b %-d").to_string(),
        }
    }
}

/// The agent runs that started within one hour or day.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bucket {
    pub runs: usize,
    /// Result label -> number of runs.
    pub results: BTreeMap<String, usize>,
    /// Finished runs that ended warn or bad.
    pub attention: usize,
    pub errors: usize,
    pub finished: usize,
    /// Seconds, for finished runs.
    pub durations: Vec<f64>,
    pub tokens: f64,
    /// Everything sent to models, and the part of it read from a cache.
    pub input_tokens: f64,
    pub cache_read_tokens: f64,
    /// Dollars: what runs reported plus what the price list adds.
    pub cost: f64,
    /// Model calls with no price, and ones whose cached tokens were
    /// charged at a fallback rate.
    pub unpriced_calls: usize,
    pub assumed_calls: usize,
    /// Finished runs with a good result.
    pub good: usize,
    /// Runs a person rated.
    pub rated_good: usize,
    pub rated_bad: usize,
}

impl Bucket {
    pub fn median_s(&self) -> Option<f64> {
        percentile(&self.durations, 0.5)
    }

    pub fn p95_s(&self) -> Option<f64> {
        percentile(&self.durations, 0.95)
    }

    pub fn tokens_per_run(&self) -> Option<f64> {
        (self.runs > 0).then(|| self.tokens / self.runs as f64)
    }
}

/// One eval run, placed on the same time axis as the buckets.
#[derive(Debug, Clone, PartialEq)]
pub struct EvalPoint {
    /// Position in bucket widths from the start of the first bucket.
    pub x: f64,
    pub run: String,
    pub started: DateTime<Local>,
    pub dataset: String,
    pub model: String,
    pub cases: usize,
    pub pass_rate: f64,
    pub mean_score: f64,
}

/// How one model's calls went, over every `llm` step in the window.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelStats {
    pub model: String,
    pub calls: usize,
    pub errors: usize,
    pub median_ms: Option<f64>,
    /// Median generation speed, from steps that reported `tokens_per_sec`.
    pub tokens_per_sec: Option<f64>,
    /// Median time to first token, from steps that reported `ttft_ms`.
    pub ttft_ms: Option<f64>,
    pub tokens: f64,
    /// Dollars for this model's calls. None when none of them could be
    /// costed (no reported cost and no price for the model).
    pub cost: Option<f64>,
}

#[derive(Default)]
struct ModelTally {
    cost: Option<f64>,
    calls: usize,
    errors: usize,
    durations: Vec<f64>,
    speeds: Vec<f64>,
    first_tokens: Vec<f64>,
    tokens: f64,
}

/// Adds a run's model calls to the tally. A step that doesn't name its
/// model is counted under the run's `model` attribute.
fn tally_models(run: &Run, prices: &Prices, tally: &mut BTreeMap<String, ModelTally>) {
    for step in run.steps.iter().filter(|step| step.event.step_type == StepType::Llm) {
        let model = step
            .event
            .model
            .clone()
            .or_else(|| run.attrs.get("model").cloned())
            .unwrap_or_else(|| "(not given)".to_string());
        let entry = tally.entry(model).or_default();
        let metric = |name: &str| step.event.metrics.get(name).copied();
        entry.calls += 1;
        if let Some(usd) = prices::step_cost(step, run, prices).usd() {
            *entry.cost.get_or_insert(0.0) += usd;
        }
        entry.tokens += prices::Usage::of(&step.event.metrics).total();
        if step.event.ok {
            entry.durations.push(step.event.duration_ms);
            entry.speeds.extend(metric("tokens_per_sec"));
            entry.first_tokens.extend(metric("ttft_ms"));
        } else {
            entry.errors += 1;
        }
    }
}

/// Totals over the whole window.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub runs: usize,
    pub finished: usize,
    pub attention: usize,
    pub errors: usize,
    pub median_s: Option<f64>,
    pub p95_s: Option<f64>,
    pub tokens_per_run: Option<f64>,
    pub input_tokens: f64,
    pub cache_read_tokens: f64,
    pub cost: f64,
    pub unpriced_calls: usize,
    pub assumed_calls: usize,
    /// Finished runs with a good result.
    pub good: usize,
    pub rated_good: usize,
    pub rated_bad: usize,
}

impl Summary {
    /// Share of everything sent to models that was read from a cache.
    /// None when nothing was.
    pub fn cache_read_share(&self) -> Option<f64> {
        (self.cache_read_tokens > 0.0 && self.input_tokens > 0.0).then(|| self.cache_read_tokens / self.input_tokens)
    }

    pub fn cost_per_run(&self) -> Option<f64> {
        (self.runs > 0 && self.cost > 0.0).then(|| self.cost / self.runs as f64)
    }

    /// Everything spent in the window, failures included, divided by the
    /// runs that came out well: what a good result actually costs.
    pub fn cost_per_good_result(&self) -> Option<f64> {
        (self.good > 0 && self.cost > 0.0).then(|| self.cost / self.good as f64)
    }


    /// Share of finished runs that need a look.
    pub fn attention_rate(&self) -> Option<f64> {
        (self.finished > 0).then(|| self.attention as f64 / self.finished as f64)
    }

    pub fn error_rate(&self) -> Option<f64> {
        (self.finished > 0).then(|| self.errors as f64 / self.finished as f64)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Trends {
    pub grain: Grain,
    /// Local time at the start of the first bucket.
    pub first: NaiveDateTime,
    pub buckets: Vec<Bucket>,
    /// Every result label seen, with its level (None: still running),
    /// ordered good, then warn, then bad, then running.
    pub labels: Vec<(String, Option<Level>)>,
    pub evals: Vec<EvalPoint>,
    /// Model calls in the window, busiest model first.
    pub models: Vec<ModelStats>,
    /// Why people rated runs bad, most common reason first.
    pub bad_reasons: Vec<(String, usize)>,
    pub summary: Summary,
    /// The same totals for the window of equal length just before this
    /// one. None for `Range::All`.
    pub previous: Option<Summary>,
}

impl Trends {
    pub fn bucket_label(&self, index: usize) -> String {
        self.grain.label(self.first + Duration::seconds(self.grain.seconds() * index as i64))
    }
}

/// The value below which `q` of the values fall (nearest rank).
pub fn percentile(values: &[f64], q: f64) -> Option<f64> {
    let mut sorted: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(f64::total_cmp);
    let rank = (q * sorted.len() as f64).ceil() as usize;
    Some(sorted[rank.clamp(1, sorted.len()) - 1])
}

/// Builds the roll-up for runs of `solution` (None: every solution) that
/// started within `range` before `now`.
pub fn build<'a>(
    runs: impl Iterator<Item = &'a Run> + Clone,
    solution: Option<&str>,
    range: Range,
    now: DateTime<Local>,
    prices: &Prices,
) -> Trends {
    let wanted = |run: &&Run| solution.is_none_or(|name| run.solution == name);
    let local = |run: &Run| run.started.with_timezone(&Local);

    let earliest = runs.clone().filter(wanted).map(local).min().unwrap_or(now).min(now);
    let from = match range.hours() {
        Some(hours) => now - Duration::hours(hours),
        None => earliest,
    };
    let grain = if (now - from).num_hours() <= 48 { Grain::Hour } else { Grain::Day };
    let first = grain.floor(from.naive_local());
    let width = grain.seconds();
    let count = ((now.naive_local() - first).num_seconds() / width + 1).max(1) as usize;

    let mut buckets = vec![Bucket::default(); count];
    let mut levels: BTreeMap<String, Option<Level>> = BTreeMap::new();
    let mut evals = Vec::new();
    let mut all_durations = Vec::new();
    let mut previous_runs = Vec::new();
    let mut model_tally = BTreeMap::new();
    let mut reasons: BTreeMap<String, usize> = BTreeMap::new();

    for run in runs.filter(wanted) {
        let started = local(run);
        if started > now {
            continue;
        }
        if started < from {
            // Only what the previous-window comparison needs.
            if let Some(hours) = range.hours()
                && started >= from - Duration::hours(hours) {
                    previous_runs.push(run);
                }
            continue;
        }
        tally_models(run, prices, &mut model_tally);
        if let Some(feedback) = run.feedback.as_ref().filter(|feedback| feedback.rating == Rating::Bad) {
            let reason = feedback.reason.clone().unwrap_or_else(|| NO_REASON.to_string());
            *reasons.entry(reason).or_default() += 1;
        }
        let offset = (started.naive_local() - first).num_seconds().max(0);
        if run.run_type() == RunType::Eval {
            let summary = run.eval_summary();
            if summary.cases > 0 {
                evals.push(EvalPoint {
                    x: offset as f64 / width as f64,
                    run: run.id.clone(),
                    started,
                    dataset: attr(run, "dataset"),
                    model: attr(run, "model"),
                    cases: summary.cases,
                    pass_rate: summary.pass_rate,
                    mean_score: summary.mean_score,
                });
            }
            continue;
        }

        let bucket = &mut buckets[((offset / width) as usize).min(count - 1)];
        add(bucket, run, prices);
        if let Some(end) = &run.ended {
            all_durations.push(end.at_s);
        }
        let level = levels.entry(run.result_label().to_string()).or_insert(None);
        // If a label was ever used for a worse result, show it as that.
        *level = (*level).max(run.result_level());
    }
    evals.sort_by_key(|a| a.started);

    let mut labels: Vec<(String, Option<Level>)> = levels.into_iter().collect();
    // Good, warn, bad, then still running; alphabetical within each.
    labels.sort_by_key(|(label, level)| (level.is_none(), *level, label.clone()));

    let previous = range.hours().map(|_| {
        let mut bucket = Bucket::default();
        let mut durations = Vec::new();
        for run in previous_runs.iter().filter(|run| run.run_type() == RunType::Agent) {
            add(&mut bucket, run, prices);
            durations.extend(run.ended.as_ref().map(|end| end.at_s));
        }
        summarize(std::slice::from_ref(&bucket), &durations)
    });

    let mut models: Vec<ModelStats> = model_tally
        .into_iter()
        .map(|(model, tally)| ModelStats {
            model,
            calls: tally.calls,
            errors: tally.errors,
            median_ms: percentile(&tally.durations, 0.5),
            tokens_per_sec: percentile(&tally.speeds, 0.5),
            ttft_ms: percentile(&tally.first_tokens, 0.5),
            tokens: tally.tokens,
            cost: tally.cost,
        })
        .collect();
    models.sort_by(|a, b| b.calls.cmp(&a.calls).then_with(|| a.model.cmp(&b.model)));

    let mut bad_reasons: Vec<(String, usize)> = reasons.into_iter().collect();
    bad_reasons.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    Trends {
        grain,
        first,
        models,
        bad_reasons,
        summary: summarize(&buckets, &all_durations),
        buckets,
        labels,
        evals,
        previous,
    }
}

fn attr(run: &Run, key: &str) -> String {
    run.attrs.get(key).cloned().unwrap_or_else(|| "(none)".to_string())
}

/// Shown for a bad rating that came without a reason.
pub const NO_REASON: &str = "(no reason given)";

fn add(bucket: &mut Bucket, run: &Run, prices: &Prices) {
    bucket.runs += 1;
    let cost = prices::run_cost(run, prices);
    bucket.cost += cost.usd;
    bucket.unpriced_calls += cost.unpriced_calls;
    bucket.assumed_calls += cost.assumed_calls;
    bucket.input_tokens += run.totals.all_input_tokens();
    bucket.cache_read_tokens += run.totals.cache_read_tokens;
    match run.feedback.as_ref().map(|feedback| feedback.rating) {
        Some(Rating::Good) => bucket.rated_good += 1,
        Some(Rating::Bad) => bucket.rated_bad += 1,
        None => {}
    }
    *bucket.results.entry(run.result_label().to_string()).or_default() += 1;
    bucket.tokens += run.totals.all_input_tokens() + run.totals.output_tokens;
    if let Some(end) = &run.ended {
        bucket.finished += 1;
        bucket.durations.push(end.at_s);
        if run.needs_attention() {
            bucket.attention += 1;
        }
        match run.result_level() {
            Some(Level::Bad) => bucket.errors += 1,
            Some(Level::Good) => bucket.good += 1,
            _ => {}
        }
    }
}

fn summarize(buckets: &[Bucket], durations: &[f64]) -> Summary {
    let runs: usize = buckets.iter().map(|b| b.runs).sum();
    let tokens: f64 = buckets.iter().map(|b| b.tokens).sum();
    Summary {
        runs,
        finished: buckets.iter().map(|b| b.finished).sum(),
        attention: buckets.iter().map(|b| b.attention).sum(),
        errors: buckets.iter().map(|b| b.errors).sum(),
        median_s: percentile(durations, 0.5),
        p95_s: percentile(durations, 0.95),
        tokens_per_run: (runs > 0).then(|| tokens / runs as f64),
        input_tokens: buckets.iter().map(|b| b.input_tokens).sum(),
        cache_read_tokens: buckets.iter().map(|b| b.cache_read_tokens).sum(),
        cost: buckets.iter().map(|b| b.cost).sum(),
        unpriced_calls: buckets.iter().map(|b| b.unpriced_calls).sum(),
        assumed_calls: buckets.iter().map(|b| b.assumed_calls).sum(),
        good: buckets.iter().map(|b| b.good).sum(),
        rated_good: buckets.iter().map(|b| b.rated_good).sum(),
        rated_bad: buckets.iter().map(|b| b.rated_bad).sum(),
    }
}

/// The latest eval result for each dataset and model, newest first.
pub fn latest_by_model(evals: &[EvalPoint]) -> Vec<(&EvalPoint, usize)> {
    let mut latest: BTreeMap<(&str, &str), (&EvalPoint, usize)> = BTreeMap::new();
    for point in evals {
        let entry = latest.entry((&point.dataset, &point.model)).or_insert((point, 0));
        entry.1 += 1;
        if point.started >= entry.0.started {
            entry.0 = point;
        }
    }
    let mut rows: Vec<_> = latest.into_values().collect();
    rows.sort_by(|a, b| b.0.started.cmp(&a.0.started));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::parse_line;
    use crate::store::Store;
    use chrono::TimeZone;

    /// A time `hours_ago` before `now`, as an event timestamp.
    fn ts(now: DateTime<Local>, hours_ago: f64) -> String {
        (now - Duration::seconds((hours_ago * 3600.0) as i64)).to_rfc3339()
    }

    fn agent(store: &mut Store, id: &str, solution: &str, start: String, secs: i64, end: &str, tokens: u32) {
        let started = DateTime::parse_from_rfc3339(&start).unwrap();
        let finish = (started + Duration::seconds(secs)).to_rfc3339();
        let mut lines = vec![
            format!(r#"{{"v":1,"ts":"{start}","run":"{id}","kind":"run.start","run_type":"agent","solution":"{solution}"}}"#),
            format!(r#"{{"v":1,"ts":"{finish}","run":"{id}","kind":"step","name":"call","step_type":"llm","duration_ms":10,"status":"ok","metrics":{{"input_tokens":{tokens},"output_tokens":0}}}}"#),
        ];
        if !end.is_empty() {
            lines.push(format!(r#"{{"v":1,"ts":"{finish}","run":"{id}","kind":"run.end",{end}}}"#));
        }
        for line in lines {
            store.apply(parse_line(&line).unwrap());
        }
    }

    fn eval(store: &mut Store, id: &str, start: String, model: &str, passed: &[bool]) {
        let mut lines = vec![format!(
            r#"{{"v":1,"ts":"{start}","run":"{id}","kind":"run.start","run_type":"eval","solution":"inv","attrs":{{"dataset":"golden","model":"{model}"}}}}"#
        )];
        for (n, pass) in passed.iter().enumerate() {
            lines.push(format!(
                r#"{{"v":1,"ts":"{start}","run":"{id}","kind":"eval.case","case":"c{n}","passed":{pass},"score":{}}}"#,
                if *pass { 1.0 } else { 0.5 }
            ));
        }
        lines.push(format!(r#"{{"v":1,"ts":"{start}","run":"{id}","kind":"run.end","status":"ok"}}"#));
        for line in lines {
            store.apply(parse_line(&line).unwrap());
        }
    }

    const OK: &str = r#""status":"ok","outcome":"COMPLETED","outcome_level":"good""#;
    const REVIEW: &str = r#""status":"ok","outcome":"NEEDS_REVIEW","outcome_level":"warn""#;
    const FAILED: &str = r#""status":"error","outcome":"FAILED","outcome_level":"bad""#;

    fn noon() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 12, 18, 12, 30, 0).unwrap()
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let values = [5.0, 1.0, 3.0, 2.0, 4.0];
        assert_eq!(percentile(&values, 0.5), Some(3.0));
        assert_eq!(percentile(&values, 0.95), Some(5.0));
        assert_eq!(percentile(&values, 0.0), Some(1.0));
        assert_eq!(percentile(&[7.0], 0.95), Some(7.0));
        assert_eq!(percentile(&[], 0.5), None);
        assert_eq!(percentile(&[f64::NAN, 2.0], 0.5), Some(2.0));
    }

    #[test]
    fn a_day_is_bucketed_by_hour() {
        let now = noon();
        let mut store = Store::default();
        agent(&mut store, "a", "inv", ts(now, 0.25), 10, OK, 1000); // 12:15
        agent(&mut store, "b", "inv", ts(now, 0.4), 30, REVIEW, 3000); // 12:06
        agent(&mut store, "c", "inv", ts(now, 3.0), 20, FAILED, 2000); // 09:30
        agent(&mut store, "d", "inv", ts(now, 1.0), 5, "", 0); // 11:30, still running
        agent(&mut store, "old", "inv", ts(now, 30.0), 99, FAILED, 500); // previous window
        agent(&mut store, "other", "chat", ts(now, 0.5), 7, OK, 100);

        let trends = build(store.runs.values(), Some("inv"), Range::Day, now, &Prices::default());
        assert_eq!(trends.grain, Grain::Hour);
        // 12:00 yesterday through 12:00 today.
        assert_eq!(trends.buckets.len(), 25);
        assert_eq!(trends.bucket_label(0), "12:00");
        assert_eq!(trends.bucket_label(24), "12:00");

        let last = &trends.buckets[24];
        assert_eq!((last.runs, last.finished, last.attention, last.errors), (2, 2, 1, 0));
        assert_eq!(last.results["COMPLETED"], 1);
        assert_eq!(last.results["NEEDS_REVIEW"], 1);
        assert_eq!(last.median_s(), Some(10.0));
        assert_eq!(last.p95_s(), Some(30.0));
        assert_eq!(last.tokens_per_run(), Some(2000.0));
        assert_eq!(trends.buckets[21].results["FAILED"], 1);
        assert_eq!(trends.buckets[23].results["running"], 1);
        assert_eq!(trends.buckets[23].finished, 0);
        assert_eq!(trends.buckets[0].tokens_per_run(), None);

        // Good first, then warn, bad, and running last.
        let labels: Vec<&str> = trends.labels.iter().map(|(label, _)| label.as_str()).collect();
        assert_eq!(labels, ["COMPLETED", "NEEDS_REVIEW", "FAILED", "running"]);
        assert_eq!(trends.labels[1].1, Some(Level::Warn));
        assert_eq!(trends.labels[3].1, None);

        let s = &trends.summary;
        assert_eq!((s.runs, s.finished, s.attention, s.errors), (4, 3, 2, 1));
        assert_eq!(s.median_s, Some(20.0));
        assert_eq!(s.p95_s, Some(30.0));
        assert_eq!(s.tokens_per_run, Some(1500.0));
        assert!((s.attention_rate().unwrap() - 2.0 / 3.0).abs() < 1e-9);
        assert!((s.error_rate().unwrap() - 1.0 / 3.0).abs() < 1e-9);

        // The 24 hours before that held one failed run.
        let before = trends.previous.as_ref().unwrap();
        assert_eq!((before.runs, before.errors), (1, 1));
        assert_eq!(before.median_s, Some(99.0));

        // Every solution together picks up the other one's run.
        let all = build(store.runs.values(), None, Range::Day, now, &Prices::default());
        assert_eq!(all.summary.runs, 5);
    }

    #[test]
    fn longer_ranges_are_bucketed_by_day() {
        let now = noon();
        let mut store = Store::default();
        agent(&mut store, "today", "inv", ts(now, 1.0), 10, OK, 100);
        agent(&mut store, "two-days", "inv", ts(now, 49.0), 10, OK, 100);
        agent(&mut store, "ten-days", "inv", ts(now, 240.0), 10, FAILED, 100);

        let week = build(store.runs.values(), None, Range::Week, now, &Prices::default());
        assert_eq!(week.grain, Grain::Day);
        assert_eq!(week.buckets.len(), 8); // Dec 11 through Dec 18
        assert_eq!(week.bucket_label(0), "Dec 11");
        assert_eq!(week.bucket_label(7), "Dec 18");
        assert_eq!(week.buckets[7].runs, 1);
        assert_eq!(week.buckets[5].runs, 1);
        assert_eq!(week.summary.runs, 2);
        assert_eq!(week.previous.as_ref().unwrap().runs, 1);

        // "All" starts at the first run and has nothing to compare with.
        let all = build(store.runs.values(), None, Range::All, now, &Prices::default());
        assert_eq!(all.bucket_label(0), "Dec 8");
        assert_eq!(all.buckets.len(), 11);
        assert_eq!(all.summary.runs, 3);
        assert_eq!(all.previous, None);
    }

    #[test]
    fn an_empty_store_still_gives_a_window() {
        let trends = build(Store::default().runs.values(), None, Range::Week, noon(), &Prices::default());
        assert_eq!(trends.buckets.len(), 8);
        assert_eq!(trends.summary, Summary::default());
        assert_eq!(trends.summary.attention_rate(), None);
        assert!(trends.labels.is_empty() && trends.evals.is_empty());

        let all = build(Store::default().runs.values(), None, Range::All, noon(), &Prices::default());
        assert_eq!(all.buckets.len(), 1);
    }

    #[test]
    fn model_calls_are_tallied_per_model() {
        let now = noon();
        let start = ts(now, 2.0);
        let step = |model: &str, ms: u32, status: &str, metrics: &str| {
            let model = if model.is_empty() { String::new() } else { format!(r#""model":"{model}","#) };
            format!(r#"{{"v":1,"ts":"{start}","run":"r","kind":"step","name":"call","step_type":"llm",{model}"duration_ms":{ms},"status":"{status}","metrics":{{{metrics}}}}}"#)
        };
        let lines = [
            format!(r#"{{"v":1,"ts":"{start}","run":"r","kind":"run.start","run_type":"agent","solution":"inv","attrs":{{"model":"run-model"}}}}"#),
            step("qwen", 1000, "ok", r#""input_tokens":100,"output_tokens":50,"tokens_per_sec":40,"ttft_ms":300"#),
            step("qwen", 3000, "ok", r#""input_tokens":100,"output_tokens":50,"tokens_per_sec":20"#),
            step("qwen", 2000, "ok", ""),
            step("qwen", 9000, "error", ""),
            step("", 500, "ok", r#""input_tokens":10"#),
            // Not a model call, so not counted.
            format!(r#"{{"v":1,"ts":"{start}","run":"r","kind":"step","name":"read","step_type":"tool","model":"qwen","duration_ms":5,"status":"ok"}}"#),
        ];
        let mut store = Store::default();
        for line in &lines {
            store.apply(parse_line(line).unwrap());
        }
        let trends = build(store.runs.values(), None, Range::Day, now, &Prices::default());
        assert_eq!(trends.models.len(), 2);
        let qwen = &trends.models[0];
        assert_eq!((qwen.model.as_str(), qwen.calls, qwen.errors), ("qwen", 4, 1));
        assert_eq!(qwen.median_ms, Some(2000.0)); // the failed call's time is left out
        assert_eq!(qwen.tokens_per_sec, Some(20.0));
        assert_eq!(qwen.ttft_ms, Some(300.0));
        assert_eq!(qwen.tokens, 300.0);
        // A step with no model of its own falls back to the run's.
        let other = &trends.models[1];
        assert_eq!((other.model.as_str(), other.calls, other.tokens_per_sec), ("run-model", 1, None));

        // Outside the window: nothing.
        assert!(build(store.runs.values(), None, Range::Day, now - Duration::days(3), &Prices::default()).models.is_empty());
    }

    #[test]
    fn cost_and_feedback_are_rolled_up() {
        let now = noon();
        let mut store = Store::default();
        // Three runs of a million input tokens each: two good, one failed.
        agent(&mut store, "a", "inv", ts(now, 3.0), 5, OK, 1_000_000);
        agent(&mut store, "b", "inv", ts(now, 2.0), 5, OK, 1_000_000);
        agent(&mut store, "c", "inv", ts(now, 1.0), 5, FAILED, 1_000_000);
        for line in [
            format!(r#"{{"v":1,"ts":"{}","run":"a","kind":"feedback","rating":"good"}}"#, ts(now, 0.5)),
            format!(r#"{{"v":1,"ts":"{}","run":"b","kind":"feedback","rating":"bad","reason":"wrong total"}}"#, ts(now, 0.5)),
            format!(r#"{{"v":1,"ts":"{}","run":"c","kind":"feedback","rating":"bad"}}"#, ts(now, 0.5)),
        ] {
            store.apply(parse_line(&line).unwrap());
        }
        // The steps name no model, so the price is found through the run... which
        // names none either: nothing can be costed.
        let unpriced = build(store.runs.values(), None, Range::Day, now, &Prices::default());
        assert_eq!(unpriced.summary.cost, 0.0);
        assert_eq!(unpriced.summary.cost_per_good_result(), None);
        assert_eq!(unpriced.models[0].cost, None);

        for id in ["a", "b", "c"] {
            store.runs.get_mut(id).unwrap().attrs.insert("model".into(), "hosted-large".into());
        }
        let prices = Prices { by_model: [("hosted".to_string(), prices::Price { input: 2.0, output: 8.0, ..prices::Price::default() })].into() };
        let trends = build(store.runs.values(), None, Range::Day, now, &prices);
        let s = &trends.summary;
        assert!((s.cost - 6.0).abs() < 1e-9);
        assert_eq!((s.good, s.rated_good, s.rated_bad), (2, 1, 2));
        assert_eq!(s.cost_per_run(), Some(2.0));
        // $6 spent, two good results: the failed run's cost is carried by the good ones.
        assert_eq!(s.cost_per_good_result(), Some(3.0));
        assert_eq!(trends.models[0].cost, Some(6.0));
        assert_eq!(trends.bad_reasons, [(NO_REASON.to_string(), 1), ("wrong total".to_string(), 1)]);
        assert_eq!(trends.buckets.iter().map(|b| b.cost).sum::<f64>(), 6.0);
    }

    #[test]
    fn eval_runs_become_points_not_buckets() {
        let now = noon();
        let mut store = Store::default();
        eval(&mut store, "e1", ts(now, 60.0), "qwen2.5", &[true, true, false, false]);
        eval(&mut store, "e2", ts(now, 36.0), "qwen3.8", &[true, true, true, false]);
        eval(&mut store, "e3", ts(now, 12.0), "qwen3.8", &[true, true, true, true]);

        let trends = build(store.runs.values(), None, Range::Week, now, &Prices::default());
        assert_eq!(trends.summary.runs, 0);
        assert_eq!(trends.evals.len(), 3);
        let rates: Vec<f64> = trends.evals.iter().map(|e| e.pass_rate).collect();
        assert_eq!(rates, [0.5, 0.75, 1.0]);
        assert_eq!(trends.evals[0].dataset, "golden");
        // Dec 16 00:30 is 5 days and half an hour after the first bucket (Dec 11 00:00).
        assert!((trends.evals[0].x - (5.0 + 0.5 / 24.0)).abs() < 1e-6);

        let rows = latest_by_model(&trends.evals);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].0.model.as_str(), rows[0].0.run.as_str(), rows[0].1), ("qwen3.8", "e3", 2));
        assert_eq!((rows[1].0.model.as_str(), rows[1].1), ("qwen2.5", 1));
    }
}
