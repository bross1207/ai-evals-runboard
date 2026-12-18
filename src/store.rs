//! In-memory model built from events: runs, their steps, metrics, logs and
//! eval cases, plus the eval comparison logic. No UI code here.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};

use crate::event::{Body, CaseEvent, Event, RunType, StepEvent, StepType};

/// A score change smaller than this is treated as "unchanged".
pub const SCORE_NOISE: f64 = 0.05;

#[derive(Debug, Default)]
pub struct Store {
    pub runs: BTreeMap<String, Run>,
    pub bad_lines: usize,
    pub unknown_events: usize,
}

impl Store {
    pub fn apply(&mut self, event: Event) {
        if let Body::Unknown(_) = event.body {
            self.unknown_events += 1;
        }
        self.runs
            .entry(event.run.clone())
            .or_insert_with(|| Run::new(&event.run, event.ts))
            .apply(event);
    }

    /// Run ids, newest first.
    pub fn newest_first(&self) -> Vec<&Run> {
        let mut runs: Vec<&Run> = self.runs.values().collect();
        runs.sort_by(|a, b| b.started.cmp(&a.started).then_with(|| b.id.cmp(&a.id)));
        runs
    }
}

#[derive(Debug)]
pub struct Run {
    pub id: String,
    pub solution: String,
    pub title: Option<String>,
    declared_type: Option<RunType>,
    pub attrs: BTreeMap<String, String>,
    /// Timestamp of the first event; all `*_s` fields are seconds after it.
    pub started: DateTime<Utc>,
    pub last_event: DateTime<Utc>,
    pub ended: Option<RunEnd>,
    pub steps: Vec<Step>,
    /// Steps announced with `step.start` that haven't finished.
    pub open_steps: Vec<OpenStep>,
    /// Series name -> [seconds since start, value] points.
    pub metrics: BTreeMap<String, Vec<[f64; 2]>>,
    pub logs: Vec<LogLine>,
    pub cases: Vec<Case>,
    pub totals: Totals,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunEnd {
    pub at_s: f64,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Step {
    pub start_s: f64,
    pub end_s: f64,
    pub event: StepEvent,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenStep {
    pub span: String,
    pub name: String,
    pub step_type: StepType,
    pub start_s: f64,
}

#[derive(Debug, Clone)]
pub struct LogLine {
    pub at_s: f64,
    pub level: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct Case {
    pub event: CaseEvent,
}

impl Case {
    pub fn duration_ms(&self) -> Option<f64> {
        self.event.metrics.get("duration_ms").copied()
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Totals {
    pub input_tokens: f64,
    pub output_tokens: f64,
    pub cost_usd: f64,
    pub errors: usize,
}

impl Run {
    fn new(id: &str, first_event: DateTime<Utc>) -> Run {
        Run {
            id: id.to_string(),
            solution: "unknown".into(),
            title: None,
            declared_type: None,
            attrs: BTreeMap::new(),
            started: first_event,
            last_event: first_event,
            ended: None,
            steps: Vec::new(),
            open_steps: Vec::new(),
            metrics: BTreeMap::new(),
            logs: Vec::new(),
            cases: Vec::new(),
            totals: Totals::default(),
        }
    }

    fn seconds(&self, ts: DateTime<Utc>) -> f64 {
        (ts - self.started).num_milliseconds() as f64 / 1000.0
    }

    fn apply(&mut self, event: Event) {
        self.last_event = self.last_event.max(event.ts);
        let at_s = self.seconds(event.ts);

        match event.body {
            Body::RunStart { run_type, solution, title, attrs } => {
                self.declared_type = Some(run_type);
                self.solution = solution;
                self.title = title;
                self.attrs = attrs;
            }
            Body::RunEnd { status, error } => {
                self.ended = Some(RunEnd { at_s, status, error });
                self.open_steps.clear();
            }
            Body::StepStart { span, name, step_type } => {
                self.open_steps.retain(|open| open.span != span);
                self.open_steps.push(OpenStep { span, name, step_type, start_s: at_s });
            }
            Body::Step(step) => {
                if let Some(span) = &step.span {
                    self.open_steps.retain(|open| &open.span != span);
                }
                self.totals.add(&step.metrics);
                if !step.ok {
                    self.totals.errors += 1;
                }
                // `ts` is when the step finished (SPEC.md §3.3).
                let start_s = (at_s - step.duration_ms / 1000.0).max(0.0);
                self.steps.push(Step { start_s, end_s: at_s, event: step });
            }
            Body::Metric(metrics) => {
                for (name, value) in metrics {
                    self.metrics.entry(name).or_default().push([at_s, value]);
                }
            }
            Body::Log { level, message } => {
                if level == "error" {
                    self.totals.errors += 1;
                }
                self.logs.push(LogLine { at_s, level, message });
            }
            Body::EvalCase(case) => {
                self.totals.add(&case.metrics);
                self.cases.push(Case { event: case });
            }
            Body::Unknown(_) => {}
        }
    }

    /// What `run.start` said, or a guess from the content if it's missing.
    pub fn run_type(&self) -> RunType {
        self.declared_type.unwrap_or(if self.cases.is_empty() {
            RunType::Agent
        } else {
            RunType::Eval
        })
    }

    pub fn display_title(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.id)
    }

    pub fn status(&self) -> Status {
        match &self.ended {
            None => Status::Running,
            Some(end) if end.status == "ok" => Status::Ok,
            Some(end) if end.status == "cancelled" => Status::Cancelled,
            Some(_) => Status::Error,
        }
    }

    /// Length of the run in seconds: to its end, or to `now` while running.
    pub fn elapsed_s(&self, now: DateTime<Utc>) -> f64 {
        match &self.ended {
            Some(end) => end.at_s,
            None => self.seconds(now.max(self.last_event)),
        }
    }

    pub fn eval_summary(&self) -> EvalSummary {
        let n = self.cases.len();
        if n == 0 {
            return EvalSummary::default();
        }
        let passed = self.cases.iter().filter(|c| c.event.passed).count();
        let durations: Vec<f64> = self.cases.iter().filter_map(Case::duration_ms).collect();
        EvalSummary {
            cases: n,
            passed,
            pass_rate: passed as f64 / n as f64,
            mean_score: self.cases.iter().map(|c| c.event.score).sum::<f64>() / n as f64,
            mean_duration_ms: (!durations.is_empty())
                .then(|| durations.iter().sum::<f64>() / durations.len() as f64),
            cost_usd: self.totals.cost_usd,
        }
    }
}

impl Totals {
    fn add(&mut self, metrics: &BTreeMap<String, f64>) {
        let get = |name: &str| metrics.get(name).copied().unwrap_or(0.0);
        self.input_tokens += get("input_tokens");
        self.output_tokens += get("output_tokens");
        self.cost_usd += get("cost_usd");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    Ok,
    Error,
    Cancelled,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Running => "running",
            Status::Ok => "ok",
            Status::Error => "error",
            Status::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct EvalSummary {
    pub cases: usize,
    pub passed: usize,
    pub pass_rate: f64,
    pub mean_score: f64,
    pub mean_duration_ms: Option<f64>,
    pub cost_usd: f64,
}

/// How a case in the current run relates to the same case in a baseline run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// No baseline selected.
    None,
    /// The case isn't in the baseline.
    New,
    Unchanged,
    Improved,
    Regressed,
}

impl Change {
    pub fn label(self) -> &'static str {
        match self {
            Change::None => "",
            Change::New => "new",
            Change::Unchanged => "same",
            Change::Improved => "improved",
            Change::Regressed => "regressed",
        }
    }
}

/// One row of the eval table: a case, and its counterpart in the baseline.
#[derive(Debug, Clone, Copy)]
pub struct CaseRow<'a> {
    pub case: &'a Case,
    pub baseline: Option<&'a Case>,
    pub change: Change,
}

impl CaseRow<'_> {
    pub fn score_delta(&self) -> Option<f64> {
        self.baseline.map(|base| self.case.event.score - base.event.score)
    }
}

/// Pairs each case of `current` with the case of the same id in `baseline`.
pub fn compare<'a>(current: &'a Run, baseline: Option<&'a Run>) -> Vec<CaseRow<'a>> {
    // If a case id repeats within a run, the last result wins.
    let by_id: HashMap<&str, &Case> = baseline
        .map(|run| run.cases.iter().map(|c| (c.event.case.as_str(), c)).collect())
        .unwrap_or_default();

    current
        .cases
        .iter()
        .map(|case| {
            let base = by_id.get(case.event.case.as_str()).copied();
            let change = match (baseline, base) {
                (None, _) => Change::None,
                (Some(_), None) => Change::New,
                (Some(_), Some(base)) => classify(&case.event, &base.event),
            };
            CaseRow { case, baseline: base, change }
        })
        .collect()
}

/// A flip between pass and fail always counts. Otherwise the score has to
/// move by more than `SCORE_NOISE`.
fn classify(current: &CaseEvent, baseline: &CaseEvent) -> Change {
    let delta = current.score - baseline.score;
    if baseline.passed && !current.passed {
        Change::Regressed
    } else if !baseline.passed && current.passed {
        Change::Improved
    } else if delta < -SCORE_NOISE {
        Change::Regressed
    } else if delta > SCORE_NOISE {
        Change::Improved
    } else {
        Change::Unchanged
    }
}

/// Counts of each kind of change, for the summary line.
pub fn change_counts(rows: &[CaseRow]) -> (usize, usize, usize) {
    let count = |change: Change| rows.iter().filter(|r| r.change == change).count();
    (count(Change::Regressed), count(Change::Improved), count(Change::New))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::parse_line;

    fn store(lines: &[&str]) -> Store {
        let mut store = Store::default();
        for line in lines {
            match parse_line(line) {
                Ok(event) => store.apply(event),
                Err(_) => store.bad_lines += 1,
            }
        }
        store
    }

    const AGENT: &[&str] = &[
        r#"{"v":1,"ts":"2026-12-16T21:00:00.000Z","run":"a1","kind":"run.start","run_type":"agent","solution":"demo","title":"Demo run","attrs":{"model":"qwen","temperature":0.2}}"#,
        r#"{"v":1,"ts":"2026-12-16T21:00:00.100Z","run":"a1","kind":"step.start","span":"s1","name":"plan","step_type":"llm"}"#,
        r#"{"v":1,"ts":"2026-12-16T21:00:02.100Z","run":"a1","kind":"step","span":"s1","name":"plan","step_type":"llm","duration_ms":2000,"status":"ok","metrics":{"input_tokens":800,"output_tokens":150,"cost_usd":0.003}}"#,
        r#"{"v":1,"ts":"2026-12-16T21:00:02.500Z","run":"a1","kind":"step","name":"read_file","step_type":"tool","duration_ms":300,"status":"error","error":"not found"}"#,
        r#"{"v":1,"ts":"2026-12-16T21:00:03.000Z","run":"a1","kind":"metric","metrics":{"queue_depth":4}}"#,
        r#"{"v":1,"ts":"2026-12-16T21:00:04.000Z","run":"a1","kind":"metric","metrics":{"queue_depth":2}}"#,
        r#"{"v":1,"ts":"2026-12-16T21:00:04.200Z","run":"a1","kind":"log","level":"error","message":"gave up"}"#,
        r#"{"v":1,"ts":"2026-12-16T21:00:04.300Z","run":"a1","kind":"step.start","span":"s3","name":"answer","step_type":"llm"}"#,
    ];

    #[test]
    fn builds_a_live_run_from_events() {
        let store = store(AGENT);
        let run = &store.runs["a1"];
        assert_eq!(run.display_title(), "Demo run");
        assert_eq!(run.solution, "demo");
        assert_eq!(run.run_type(), RunType::Agent);
        assert_eq!(run.attrs["temperature"], "0.2");
        assert_eq!(run.status(), Status::Running);

        assert_eq!(run.steps.len(), 2);
        assert!((run.steps[0].start_s - 0.1).abs() < 1e-9);
        assert!((run.steps[0].end_s - 2.1).abs() < 1e-9);
        assert!((run.steps[1].start_s - 2.2).abs() < 1e-9);

        // s1 finished, s3 is still in flight.
        assert_eq!(run.open_steps.len(), 1);
        assert_eq!(run.open_steps[0].name, "answer");

        assert_eq!(run.metrics["queue_depth"], vec![[3.0, 4.0], [4.0, 2.0]]);
        assert_eq!(run.logs.len(), 1);
        assert_eq!(
            run.totals,
            Totals { input_tokens: 800.0, output_tokens: 150.0, cost_usd: 0.003, errors: 2 }
        );

        // While running, elapsed time keeps growing with the clock.
        let later = run.started + chrono::Duration::seconds(60);
        assert_eq!(run.elapsed_s(later), 60.0);
    }

    #[test]
    fn run_end_closes_the_run() {
        let mut lines = AGENT.to_vec();
        lines.push(r#"{"v":1,"ts":"2026-12-16T21:00:06.000Z","run":"a1","kind":"run.end","status":"error","error":"boom"}"#);
        let store = store(&lines);
        let run = &store.runs["a1"];
        assert_eq!(run.status(), Status::Error);
        assert!(run.open_steps.is_empty());
        let later = run.started + chrono::Duration::seconds(600);
        assert_eq!(run.elapsed_s(later), 6.0);
        assert_eq!(run.ended.as_ref().unwrap().error.as_deref(), Some("boom"));
    }

    #[test]
    fn counts_bad_and_unknown_lines_without_losing_good_ones() {
        let store = store(&[
            "garbage",
            r#"{"v":1,"ts":"2026-12-16T21:00:00Z","run":"x","kind":"mystery"}"#,
            r#"{"v":1,"ts":"2026-12-16T21:00:01Z","run":"x","kind":"log","level":"info","message":"hi"}"#,
        ]);
        assert_eq!(store.bad_lines, 1);
        assert_eq!(store.unknown_events, 1);
        let run = &store.runs["x"];
        assert_eq!(run.logs.len(), 1);
        // No run.start: defaults apply and the type is guessed.
        assert_eq!(run.display_title(), "x");
        assert_eq!(run.run_type(), RunType::Agent);
    }

    fn eval_run(id: &str, minute: u32, cases: &[(&str, bool, f64, f64)]) -> Vec<String> {
        let mut lines = vec![format!(
            r#"{{"v":1,"ts":"2026-12-16T21:{minute:02}:00Z","run":"{id}","kind":"run.start","run_type":"eval","solution":"demo","attrs":{{"dataset":"d1"}}}}"#
        )];
        for (case, passed, score, ms) in cases {
            lines.push(format!(
                r#"{{"v":1,"ts":"2026-12-16T21:{minute:02}:10Z","run":"{id}","kind":"eval.case","case":"{case}","passed":{passed},"score":{score},"metrics":{{"duration_ms":{ms},"cost_usd":0.01}}}}"#
            ));
        }
        lines.push(format!(
            r#"{{"v":1,"ts":"2026-12-16T21:{minute:02}:30Z","run":"{id}","kind":"run.end","status":"ok"}}"#
        ));
        lines
    }

    #[test]
    fn summarizes_and_compares_eval_runs() {
        let mut lines = eval_run(
            "base",
            1,
            &[("a", true, 0.9, 1000.0), ("b", true, 0.8, 2000.0), ("c", false, 0.2, 3000.0), ("d", true, 0.7, 1000.0)],
        );
        lines.extend(eval_run(
            "cand",
            5,
            &[
                ("a", true, 0.92, 900.0),  // within noise
                ("b", false, 0.3, 2100.0), // flipped to fail
                ("c", true, 0.75, 2500.0), // flipped to pass
                ("d", true, 0.5, 1000.0),  // still passes, score fell
                ("e", true, 1.0, 500.0),   // not in the baseline
            ],
        ));
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let store = store(&refs);
        let (base, cand) = (&store.runs["base"], &store.runs["cand"]);
        assert_eq!(cand.run_type(), RunType::Eval);

        let summary = base.eval_summary();
        assert_eq!((summary.cases, summary.passed), (4, 3));
        assert_eq!(summary.pass_rate, 0.75);
        assert!((summary.mean_score - 0.65).abs() < 1e-9);
        assert_eq!(summary.mean_duration_ms, Some(1750.0));
        assert!((summary.cost_usd - 0.04).abs() < 1e-9);

        let rows = compare(cand, Some(base));
        let changes: Vec<Change> = rows.iter().map(|r| r.change).collect();
        assert_eq!(
            changes,
            [Change::Unchanged, Change::Regressed, Change::Improved, Change::Regressed, Change::New]
        );
        assert!((rows[1].score_delta().unwrap() - -0.5).abs() < 1e-9);
        assert_eq!(rows[4].score_delta(), None);
        assert_eq!(change_counts(&rows), (2, 1, 1));

        // Without a baseline every row is plain.
        assert!(compare(cand, None).iter().all(|r| r.change == Change::None));

        // Newest first: cand started after base.
        let order: Vec<&str> = store.newest_first().iter().map(|r| r.id.as_str()).collect();
        assert_eq!(order, ["cand", "base"]);
    }

    #[test]
    fn empty_eval_summary_is_all_zero() {
        let store = store(&[r#"{"v":1,"ts":"2026-12-16T21:00:00Z","run":"e","kind":"run.start","run_type":"eval","solution":"demo"}"#]);
        assert_eq!(store.runs["e"].eval_summary(), EvalSummary::default());
        assert_eq!(store.runs["e"].run_type(), RunType::Eval);
    }
}
