//! In-memory model built from events: runs, their steps, metrics, logs and
//! eval cases, plus the eval comparison logic. No UI code here.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};

use crate::event::{Body, CaseEvent, Event, FeedbackEvent, Level, Rating, RunType, StepEvent, StepType};

/// An unfinished run with no known process is taken as abandoned after
/// this long without a new event.
pub const QUIET_LIMIT_MINUTES: i64 = 60;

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

    /// Marks runs that have no `run.end` and will never get one. Returns
    /// whether anything changed.
    ///
    /// A run that recorded its host and process id (current emitters do) is
    /// abandoned as soon as that process is gone, when it ran on this
    /// machine. `is_alive` answers that. Any other unfinished run is
    /// abandoned once it has been silent for `QUIET_LIMIT_MINUTES`; a long
    /// model call can be silent for a while, so the limit is generous.
    pub fn find_abandoned(
        &mut self,
        now: DateTime<Utc>,
        this_host: Option<&str>,
        is_alive: impl Fn(u32) -> bool,
    ) -> bool {
        let mut changed = false;
        for run in self.runs.values_mut() {
            if run.ended.is_some() || run.abandoned {
                continue;
            }
            let quiet_too_long = (now - run.last_event).num_minutes() >= QUIET_LIMIT_MINUTES;
            let gone = match run.writer() {
                Some((host, pid)) if Some(host) == this_host => !is_alive(pid),
                _ => quiet_too_long,
            };
            if gone {
                run.abandoned = true;
                run.open_steps.clear();
                changed = true;
            }
        }
        changed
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
    /// Shared texts from `prompt` events, by id.
    prompts: HashMap<String, String>,
    /// No `run.end`, and the program that was writing it is gone. Set by
    /// `Store::find_abandoned`, cleared if the run writes again.
    pub abandoned: bool,
    /// A person's latest verdict on the run, if anyone gave one.
    pub feedback: Option<Feedback>,
    /// Eval sets this run was added to: (set name, case id).
    pub promoted: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Feedback {
    pub rating: Rating,
    pub reason: Option<String>,
    pub note: Option<String>,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunEnd {
    pub at_s: f64,
    pub status: String,
    pub error: Option<String>,
    pub outcome: Option<String>,
    pub outcome_level: Option<Level>,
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
    /// Input charged at the normal rate: excludes cache reads and writes.
    pub input_tokens: f64,
    pub cache_read_tokens: f64,
    pub cache_write_tokens: f64,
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
            prompts: HashMap::new(),
            abandoned: false,
            feedback: None,
            promoted: Vec::new(),
        }
    }

    fn seconds(&self, ts: DateTime<Utc>) -> f64 {
        (ts - self.started).num_milliseconds() as f64 / 1000.0
    }

    fn apply(&mut self, event: Event) {
        // Feedback is written by a person, later, not by the run's program:
        // it says nothing about whether the run is still going or how long
        // it took, so it leaves the clock and the abandoned flag alone.
        if let Body::Feedback(feedback) = event.body {
            self.apply_feedback(feedback, event.ts);
            return;
        }
        self.abandoned = false; // it is evidently still writing
        self.last_event = self.last_event.max(event.ts);
        let at_s = self.seconds(event.ts);

        match event.body {
            Body::RunStart { run_type, solution, title, attrs } => {
                self.declared_type = Some(run_type);
                self.solution = solution;
                self.title = title;
                self.attrs = attrs;
            }
            Body::RunEnd { status, error, outcome, outcome_level } => {
                self.ended = Some(RunEnd { at_s, status, error, outcome, outcome_level });
                self.open_steps.clear();
            }
            Body::StepStart { span, name, step_type } => {
                self.open_steps.retain(|open| open.span != span);
                self.open_steps.push(OpenStep { span, name, step_type, start_s: at_s });
            }
            Body::Prompt { id, text } => {
                self.prompts.insert(id, text);
            }
            Body::Step(mut step) => {
                // Fill in shared prompts the request refers to.
                for message in step.request.iter_mut().flat_map(|request| request.messages.iter_mut()) {
                    if let Some(text) = message.prompt.as_ref().and_then(|id| self.prompts.get(id)) {
                        message.content = text.clone();
                        message.prompt = None;
                    }
                }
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
            Body::Feedback(_) | Body::Unknown(_) => {}
        }
    }

    /// The latest rating wins; a rating of none withdraws it. Being added
    /// to an eval set is remembered separately and never withdrawn.
    fn apply_feedback(&mut self, event: FeedbackEvent, at: DateTime<Utc>) {
        if let (Some(dataset), Some(case)) = (&event.dataset, &event.case) {
            let entry = (dataset.clone(), case.clone());
            if !self.promoted.contains(&entry) {
                self.promoted.push(entry);
            }
            // A line that only records the promotion carries no verdict.
            if event.rating.is_none() && event.reason.is_none() && event.note.is_none() {
                return;
            }
        }
        self.feedback =
            event.rating.map(|rating| Feedback { rating, reason: event.reason, note: event.note, at });
    }

    /// What the run was asked: its title, or failing that the input of
    /// its first step.
    pub fn main_input(&self) -> Option<&str> {
        self.title.as_deref().or_else(|| self.steps.iter().find_map(|step| step.event.input.as_deref()))
    }

    /// What the run produced: the output of its last model call, or
    /// failing that of its last step that has one.
    pub fn main_output(&self) -> Option<&str> {
        fn output(step: &Step) -> Option<&str> {
            step.event.output.as_deref().filter(|text| !text.trim().is_empty())
        }
        self.steps
            .iter()
            .rev()
            .filter(|step| step.event.step_type == StepType::Llm)
            .find_map(output)
            .or_else(|| self.steps.iter().rev().find_map(output))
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
            None if self.abandoned => Status::Abandoned,
            None => Status::Running,
            Some(end) if end.status == "ok" => Status::Ok,
            Some(end) if end.status == "cancelled" => Status::Cancelled,
            Some(_) => Status::Error,
        }
    }

    /// How the run came out, in the solution's own words when it gave an
    /// outcome ("QUARANTINED"), otherwise its status ("ok", "running").
    pub fn result_label(&self) -> &str {
        self.ended
            .as_ref()
            .and_then(|end| end.outcome.as_deref())
            .unwrap_or_else(|| self.status().label())
    }

    /// How good that result is. None while the run is still going. A run
    /// that ended in an error is bad whatever outcome level it claimed.
    pub fn result_level(&self) -> Option<Level> {
        if self.status() == Status::Abandoned {
            return Some(Level::Warn);
        }
        let end = self.ended.as_ref()?;
        let from_status = match self.status() {
            Status::Error => Level::Bad,
            Status::Cancelled => Level::Warn,
            _ => Level::Good,
        };
        Some(end.outcome_level.unwrap_or(from_status).max(from_status))
    }

    /// Finished with a result someone should look at.
    pub fn needs_attention(&self) -> bool {
        matches!(self.result_level(), Some(Level::Warn | Level::Bad))
    }

    /// Length of the run in seconds: to its end, or to `now` while running.
    pub fn elapsed_s(&self, now: DateTime<Utc>) -> f64 {
        match &self.ended {
            Some(end) => end.at_s,
            // The clock stopped when the program did.
            None if self.abandoned => self.seconds(self.last_event),
            None => self.seconds(now.max(self.last_event)),
        }
    }

    /// The process that wrote this run, if its emitter recorded one.
    fn writer(&self) -> Option<(&str, u32)> {
        Some((self.attrs.get("host")?.as_str(), self.attrs.get("pid")?.parse().ok()?))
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
    /// Everything sent to models, cached or not.
    pub fn all_input_tokens(&self) -> f64 {
        self.input_tokens + self.cache_read_tokens + self.cache_write_tokens
    }

    fn add(&mut self, metrics: &BTreeMap<String, f64>) {
        let get = |name: &str| metrics.get(name).copied().unwrap_or(0.0);
        self.input_tokens += get("input_tokens");
        self.cache_read_tokens += get("cache_read_tokens");
        self.cache_write_tokens += get("cache_write_tokens").max(get("cache_write_1h_tokens"));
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
    /// Never ended, and nothing is writing it any more.
    Abandoned,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Running => "running",
            Status::Ok => "ok",
            Status::Error => "error",
            Status::Cancelled => "cancelled",
            Status::Abandoned => "abandoned",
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

/// Failed cases that share a reason.
#[derive(Debug, Clone, PartialEq)]
pub struct FailureGroup {
    pub reason: String,
    /// Ids of the cases failing for this reason, in file order.
    pub cases: Vec<String>,
    /// How many cases failed for this reason in the baseline run. None
    /// without a baseline.
    pub in_baseline: Option<usize>,
}

/// Shown for a failed case that gives neither failure names nor an error.
pub const NO_REASON: &str = "(no reason given)";

/// Why a case failed, as short names. Its `failures` if it lists any,
/// else the first line of its error, else `NO_REASON`. Empty for a pass.
pub fn failure_reasons(case: &CaseEvent) -> Vec<String> {
    if case.passed {
        return Vec::new();
    }
    if !case.failures.is_empty() {
        let mut reasons = case.failures.clone();
        reasons.dedup();
        return reasons;
    }
    let from_error = case
        .error
        .as_deref()
        .and_then(|error| error.lines().next())
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| line.chars().take(crate::event::MAX_FAILURE_CHARS).collect::<String>());
    vec![from_error.unwrap_or_else(|| NO_REASON.to_string())]
}

/// Groups a run's failed cases by reason, biggest group first. A case that
/// failed for two reasons is in both groups.
pub fn failure_groups(current: &Run, baseline: Option<&Run>) -> Vec<FailureGroup> {
    let count = |run: &Run| {
        let mut by_reason: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for case in &run.cases {
            for reason in failure_reasons(&case.event) {
                by_reason.entry(reason).or_default().push(case.event.case.clone());
            }
        }
        by_reason
    };
    let before = baseline.map(count);
    let mut groups: Vec<FailureGroup> = count(current)
        .into_iter()
        .map(|(reason, cases)| FailureGroup {
            in_baseline: before.as_ref().map(|b| b.get(&reason).map_or(0, Vec::len)),
            reason,
            cases,
        })
        .collect();
    groups.sort_by(|a, b| b.cases.len().cmp(&a.cases.len()).then_with(|| a.reason.cmp(&b.reason)));
    groups
}

/// How the cases carrying one tag did.
#[derive(Debug, Clone, PartialEq)]
pub struct TagResult {
    pub tag: String,
    pub cases: usize,
    pub failed: usize,
    /// Failed cases with this tag in the baseline run. None without one.
    pub failed_in_baseline: Option<usize>,
}

/// Results per tag, for tags with at least one failure, worst first.
pub fn failures_by_tag(current: &Run, baseline: Option<&Run>) -> Vec<TagResult> {
    let count = |run: &Run| {
        let mut by_tag: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for case in &run.cases {
            for tag in &case.event.tags {
                let entry = by_tag.entry(tag.clone()).or_default();
                entry.0 += 1;
                entry.1 += usize::from(!case.event.passed);
            }
        }
        by_tag
    };
    let before = baseline.map(count);
    let mut rows: Vec<TagResult> = count(current)
        .into_iter()
        .filter(|(_, (_, failed))| *failed > 0)
        .map(|(tag, (cases, failed))| TagResult {
            failed_in_baseline: before.as_ref().map(|b| b.get(&tag).map_or(0, |(_, failed)| *failed)),
            tag,
            cases,
            failed,
        })
        .collect();
    rows.sort_by(|a, b| b.failed.cmp(&a.failed).then_with(|| a.tag.cmp(&b.tag)));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::parse_line;

    #[test]
    fn failed_cases_are_grouped_by_reason_and_by_tag() {
        let case = |run: &str, id: &str, passed: bool, extra: &str| {
            format!(r#"{{"v":1,"ts":"2026-12-16T21:00:00Z","run":"{run}","kind":"eval.case","case":"{id}","passed":{passed}{extra}}}"#)
        };
        let lines = [
            case("now", "c1", false, r#","failures":["payment_terms","subtotal"],"tags":["vision"]"#),
            case("now", "c2", false, r#","failures":["payment_terms"],"tags":["vision","scan"]"#),
            case("now", "c3", false, r#","error":"LLMError: timed out after 300s\nTraceback...","tags":["text"]"#),
            case("now", "c4", false, r#","tags":["text"]"#),
            case("now", "c5", true, r#","failures":["ignored on a pass"],"tags":["text","vision"]"#),
            case("before", "c1", false, r#","failures":["payment_terms"],"tags":["vision"]"#),
            case("before", "c2", true, r#","tags":["vision","scan"]"#),
            case("before", "c3", false, r#","failures":["due_date"],"tags":["text"]"#),
        ];
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let store = store(&lines);
        let (now, before) = (&store.runs["now"], &store.runs["before"]);

        let groups = failure_groups(now, Some(before));
        let shown: Vec<(&str, Vec<&str>, Option<usize>)> = groups
            .iter()
            .map(|g| (g.reason.as_str(), g.cases.iter().map(String::as_str).collect(), g.in_baseline))
            .collect();
        assert_eq!(
            shown,
            [
                ("payment_terms", vec!["c1", "c2"], Some(1)),
                (NO_REASON, vec!["c4"], Some(0)),
                ("LLMError: timed out after 300s", vec!["c3"], Some(0)),
                ("subtotal", vec!["c1"], Some(0)),
            ]
        );
        assert!(failure_groups(now, None).iter().all(|g| g.in_baseline.is_none()));
        assert!(failure_groups(before, None).iter().any(|g| g.reason == "due_date"));

        let tags = failures_by_tag(now, Some(before));
        let shown: Vec<(&str, usize, usize, Option<usize>)> =
            tags.iter().map(|t| (t.tag.as_str(), t.cases, t.failed, t.failed_in_baseline)).collect();
        // "vision" has 3 cases (one passed); "text" likewise.
        assert_eq!(
            shown,
            [("text", 3, 2, Some(1)), ("vision", 3, 2, Some(1)), ("scan", 1, 1, Some(0))]
        );
    }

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
    fn result_comes_from_the_outcome_when_there_is_one() {
        let end = |extra: &str| {
            let line = format!(
                r#"{{"v":1,"ts":"2026-12-16T21:00:05.000Z","run":"a1","kind":"run.end"{extra}}}"#
            );
            let mut lines = AGENT.to_vec();
            lines.push(&line);
            let store = store(&lines);
            let run = &store.runs["a1"];
            (run.result_label().to_string(), run.result_level(), run.needs_attention())
        };
        // Still running: no level yet.
        let running = store(AGENT);
        assert_eq!(running.runs["a1"].result_label(), "running");
        assert_eq!(running.runs["a1"].result_level(), None);
        assert!(!running.runs["a1"].needs_attention());

        // No outcome: the status speaks.
        assert_eq!(end(r#","status":"ok""#), ("ok".into(), Some(Level::Good), false));
        assert_eq!(end(r#","status":"error""#), ("error".into(), Some(Level::Bad), true));
        assert_eq!(end(r#","status":"cancelled""#), ("cancelled".into(), Some(Level::Warn), true));

        // An outcome names the result and can flag an "ok" run for attention.
        assert_eq!(
            end(r#","status":"ok","outcome":"QUARANTINED","outcome_level":"warn""#),
            ("QUARANTINED".into(), Some(Level::Warn), true)
        );
        assert_eq!(
            end(r#","status":"ok","outcome":"COMPLETED","outcome_level":"good""#),
            ("COMPLETED".into(), Some(Level::Good), false)
        );
        // Without a level an outcome is only a label.
        assert_eq!(end(r#","status":"ok","outcome":"sent""#), ("sent".into(), Some(Level::Good), false));
        // An error is never upgraded by a rosy outcome level.
        assert_eq!(
            end(r#","status":"error","outcome":"FAILED","outcome_level":"good""#),
            ("FAILED".into(), Some(Level::Bad), true)
        );
    }

    #[test]
    fn unfinished_runs_are_abandoned_when_their_program_is_gone() {
        let start = |id: &str, attrs: &str| {
            format!(r#"{{"v":1,"ts":"2026-12-16T21:00:00Z","run":"{id}","kind":"run.start","run_type":"agent","solution":"demo","attrs":{{{attrs}}}}}"#)
        };
        let open = |id: &str| {
            format!(r#"{{"v":1,"ts":"2026-12-16T21:00:01Z","run":"{id}","kind":"step.start","span":"s1","name":"call","step_type":"llm"}}"#)
        };
        let lines = [
            start("here-dead", r#""host":"mac","pid":101"#), open("here-dead"),
            start("here-alive", r#""host":"mac","pid":202"#),
            start("elsewhere", r#""host":"server","pid":101"#),
            start("no-pid", ""),
            start("finished", r#""host":"mac","pid":101"#),
            r#"{"v":1,"ts":"2026-12-16T21:00:05Z","run":"finished","kind":"run.end","status":"ok"}"#.to_string(),
        ];
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut store = store(&lines);
        let at = |minutes: i64| DateTime::parse_from_rfc3339("2026-12-16T21:00:00Z").unwrap().to_utc() + chrono::Duration::minutes(minutes);
        let alive = |pid: u32| pid == 202;
        let status = |store: &Store, id: &str| store.runs[id].status();

        // Two minutes in: only the run whose local process is gone.
        assert!(store.find_abandoned(at(2), Some("mac"), alive));
        assert_eq!(status(&store, "here-dead"), Status::Abandoned);
        assert_eq!(status(&store, "here-alive"), Status::Running);
        assert_eq!(status(&store, "elsewhere"), Status::Running); // can't see that machine's processes
        assert_eq!(status(&store, "no-pid"), Status::Running);
        assert_eq!(status(&store, "finished"), Status::Ok);
        let dead = &store.runs["here-dead"];
        assert!(dead.open_steps.is_empty());
        assert_eq!((dead.result_label(), dead.result_level(), dead.needs_attention()), ("abandoned", Some(Level::Warn), true));
        assert_eq!(dead.elapsed_s(at(500)), 1.0); // the clock stopped with it
        assert!(!store.find_abandoned(at(3), Some("mac"), alive)); // nothing new

        // After the quiet limit: the ones nobody can check.
        assert!(store.find_abandoned(at(QUIET_LIMIT_MINUTES), Some("mac"), alive));
        assert_eq!(status(&store, "elsewhere"), Status::Abandoned);
        assert_eq!(status(&store, "no-pid"), Status::Abandoned);
        assert_eq!(status(&store, "here-alive"), Status::Running); // however long it is quiet

        // A run that writes again is not abandoned after all.
        store.apply(parse_line(r#"{"v":1,"ts":"2026-12-16T23:00:00Z","run":"no-pid","kind":"log","level":"info","message":"still here"}"#).unwrap());
        assert_eq!(status(&store, "no-pid"), Status::Running);

        // Without knowing this machine's name, only the quiet rule applies.
        let mut store2 = self::store(&lines);
        assert!(!store2.find_abandoned(at(2), None, alive));
    }

    #[test]
    fn recorded_requests_get_their_shared_prompts() {
        let lines = [
            r#"{"v":1,"ts":"2026-12-16T21:00:00Z","run":"r","kind":"prompt","id":"p1","text":"You extract invoices."}"#,
            r#"{"v":1,"ts":"2026-12-16T21:00:01Z","run":"r","kind":"step","name":"a","step_type":"llm","duration_ms":5,"status":"ok","request":{"model":"qwen","messages":[{"role":"system","prompt":"p1"},{"role":"user","content":"page 1"}],"params":{"temperature":0,"max_tokens":64}}}"#,
            r#"{"v":1,"ts":"2026-12-16T21:00:02Z","run":"r","kind":"step","name":"b","step_type":"llm","duration_ms":5,"status":"ok","request":{"messages":[{"role":"system","prompt":"missing"},{"role":"user","content":"x"}],"images_omitted":2}}"#,
            r#"{"v":1,"ts":"2026-12-16T21:00:03Z","run":"r","kind":"step","name":"c","step_type":"llm","duration_ms":5,"status":"ok","request":{"messages":"nonsense"}}"#,
            r#"{"v":1,"ts":"2026-12-16T21:00:04Z","run":"r","kind":"step","name":"d","step_type":"llm","duration_ms":5,"status":"ok","request":{"messages":[{"role":"user","content":"cut"}],"truncated":true}}"#,
        ];
        let store = store(&lines);
        assert_eq!((store.bad_lines, store.unknown_events), (0, 0));
        let steps = &store.runs["r"].steps;

        let a = steps[0].event.request.as_ref().unwrap();
        assert_eq!(a.model.as_deref(), Some("qwen"));
        assert_eq!((a.messages[0].role.as_str(), a.messages[0].content.as_str()), ("system", "You extract invoices."));
        assert_eq!(a.messages[1].content, "page 1");
        assert_eq!(a.params["max_tokens"], 64);
        assert!(a.is_complete());

        // A prompt that was never written, and images left out: not replayable as sent.
        let b = steps[1].event.request.as_ref().unwrap();
        assert_eq!((b.messages[0].content.as_str(), b.messages[0].prompt.as_deref()), ("", Some("missing")));
        assert!(!b.is_complete());
        assert!(steps[2].event.request.is_none());
        assert!(!steps[3].event.request.as_ref().unwrap().is_complete());
    }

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
            Totals { input_tokens: 800.0, output_tokens: 150.0, cost_usd: 0.003, errors: 2, ..Totals::default() }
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
