//! Parsing of one line of a Runboard `.jsonl` file into a typed event.
//! The format is defined in SPEC.md; this follows its "rules for readers":
//! unknown fields and kinds are tolerated, bad lines are reported, not fatal.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

pub const SUPPORTED_VERSION: u64 = 1;

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub ts: DateTime<Utc>,
    pub run: String,
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    RunStart {
        run_type: RunType,
        solution: String,
        title: Option<String>,
        attrs: BTreeMap<String, String>,
    },
    RunEnd {
        status: String,
        error: Option<String>,
        /// The solution's own word for how the run came out, e.g. "QUARANTINED".
        outcome: Option<String>,
        outcome_level: Option<Level>,
    },
    Step(StepEvent),
    StepStart {
        span: String,
        name: String,
        step_type: StepType,
    },
    Metric(BTreeMap<String, f64>),
    /// A long text shared by several requests in the run (SPEC.md §3.8).
    Prompt {
        id: String,
        text: String,
    },
    Log {
        level: String,
        message: String,
    },
    EvalCase(CaseEvent),
    /// A person's verdict on the run (SPEC.md §3.9).
    Feedback(FeedbackEvent),
    /// A kind this version doesn't know. Kept so callers can count them.
    Unknown(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunType {
    Agent,
    Eval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum StepType {
    Llm,
    Tool,
    Retrieval,
    Other,
}

impl StepType {
    pub const ALL: [StepType; 4] = [
        StepType::Llm,
        StepType::Tool,
        StepType::Retrieval,
        StepType::Other,
    ];

    fn parse(text: Option<&str>) -> StepType {
        match text {
            Some("llm") => StepType::Llm,
            Some("tool") => StepType::Tool,
            Some("retrieval") => StepType::Retrieval,
            _ => StepType::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            StepType::Llm => "llm",
            StepType::Tool => "tool",
            StepType::Retrieval => "retrieval",
            StepType::Other => "other",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StepEvent {
    pub name: String,
    pub step_type: StepType,
    pub duration_ms: f64,
    pub ok: bool,
    pub error: Option<String>,
    pub span: Option<String>,
    /// The model that did this step, when the step says so.
    pub model: Option<String>,
    /// Everything that was sent to the model, when the step recorded it.
    pub request: Option<Request>,
    pub input: Option<String>,
    pub output: Option<String>,
    pub metrics: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CaseEvent {
    pub case: String,
    pub passed: bool,
    /// 0.0..=1.0. Defaults to 1 for passed and 0 for failed when not given.
    pub score: f64,
    pub input: Option<String>,
    pub expected: Option<String>,
    pub output: Option<String>,
    pub error: Option<String>,
    pub tags: Vec<String>,
    /// Short names for what was wrong, when the case failed: a field, a check.
    pub failures: Vec<String>,
    pub metrics: BTreeMap<String, f64>,
}

/// What a person thought of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rating {
    Good,
    Bad,
}

impl Rating {
    pub fn label(self) -> &'static str {
        match self {
            Rating::Good => "good",
            Rating::Bad => "bad",
        }
    }
}

/// Longest feedback reason kept: it is used as a group name.
pub const MAX_REASON_CHARS: usize = 80;

#[derive(Debug, Clone, PartialEq)]
pub struct FeedbackEvent {
    /// None withdraws an earlier rating.
    pub rating: Option<Rating>,
    /// A short name for what was wrong (or right): "wrong value".
    pub reason: Option<String>,
    pub note: Option<String>,
    /// Set when this run was added to an eval set: the set's name and the
    /// case id it got there.
    pub dataset: Option<String>,
    pub case: Option<String>,
}

/// The whole request of a model call (SPEC.md §3.3), kept so the call can
/// be run again.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Request {
    pub model: Option<String>,
    pub messages: Vec<Message>,
    /// Settings sent with the request: temperature, max_tokens and so on.
    pub params: BTreeMap<String, Value>,
    pub images_omitted: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: String,
    pub content: String,
    /// Set while `content` still has to be filled in from the `prompt`
    /// event with this id. None once it has been, or if it never needed to be.
    pub prompt: Option<String>,
}

impl Request {
    /// Reads a `request` object leniently. None if it has no usable messages.
    fn parse(value: &Value) -> Option<Request> {
        let messages: Vec<Message> = value
            .get("messages")?
            .as_array()?
            .iter()
            .filter_map(|message| {
                let role = message.get("role")?.as_str()?.to_string();
                let prompt = message.get("prompt").and_then(Value::as_str).map(str::to_string);
                let content = match message.get("content") {
                    Some(Value::String(text)) => text.clone(),
                    Some(Value::Null) | None => String::new(),
                    Some(other) => as_text(other),
                };
                Some(Message { role, content, prompt })
            })
            .collect();
        if messages.is_empty() {
            return None;
        }
        Some(Request {
            model: value.get("model").and_then(Value::as_str).map(str::to_string),
            messages,
            params: value
                .get("params")
                .and_then(Value::as_object)
                .map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default(),
            images_omitted: value.get("images_omitted").and_then(Value::as_u64).unwrap_or(0),
            truncated: value.get("truncated").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// Whether replaying this would send what was originally sent: nothing
    /// cut, no images left out, and every shared prompt found.
    pub fn is_complete(&self) -> bool {
        !self.truncated && self.images_omitted == 0 && self.messages.iter().all(|m| m.prompt.is_none())
    }
}

/// Limits on `eval.case` failure names (SPEC.md §3.7).
pub const MAX_FAILURE_CHARS: usize = 80;
pub const MAX_FAILURES: usize = 30;

/// Longest outcome label kept (SPEC.md §3.2).
pub const MAX_OUTCOME_CHARS: usize = 40;

/// How good or bad an outcome is, as the solution sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Good,
    Warn,
    Bad,
}

impl Level {
    pub fn parse(text: Option<&str>) -> Option<Level> {
        match text? {
            "good" => Some(Level::Good),
            "warn" => Some(Level::Warn),
            "bad" => Some(Level::Bad),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
struct Raw {
    v: Option<u64>,
    ts: String,
    run: String,
    kind: String,
    #[serde(default)]
    metrics: BTreeMap<String, Value>,
    #[serde(default)]
    attrs: BTreeMap<String, Value>,
    run_type: Option<String>,
    solution: Option<String>,
    title: Option<String>,
    status: Option<String>,
    error: Option<String>,
    outcome: Option<String>,
    outcome_level: Option<String>,
    name: Option<String>,
    step_type: Option<String>,
    duration_ms: Option<f64>,
    span: Option<String>,
    model: Option<String>,
    request: Option<Value>,
    id: Option<String>,
    text: Option<String>,
    input: Option<Value>,
    output: Option<Value>,
    expected: Option<Value>,
    level: Option<String>,
    message: Option<String>,
    case: Option<String>,
    passed: Option<bool>,
    score: Option<f64>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    failures: Vec<Value>,
    rating: Option<String>,
    reason: Option<String>,
    note: Option<String>,
    dataset: Option<String>,
}

/// The JSON shape of a line is `Raw` above. Every kind-specific field is
/// optional there; `parse_line` decides what each kind needs.
fn one_short_line(text: Option<String>, max: usize) -> Option<String> {
    text.map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|text| !text.is_empty())
        .map(|text| text.chars().take(max).collect())
}

/// Parses one line. `Err` means the line should be skipped and counted.
pub fn parse_line(line: &str) -> Result<Event, String> {
    let raw: Raw = serde_json::from_str(line).map_err(|e| e.to_string())?;

    if raw.v.unwrap_or(SUPPORTED_VERSION) > SUPPORTED_VERSION {
        return Err(format!("unsupported format version {}", raw.v.unwrap_or(0)));
    }
    if raw.run.is_empty() {
        return Err("empty run id".into());
    }
    let ts = DateTime::parse_from_rfc3339(&raw.ts)
        .map_err(|e| format!("bad timestamp {:?}: {e}", raw.ts))?
        .with_timezone(&Utc);

    let metrics: BTreeMap<String, f64> = raw
        .metrics
        .iter()
        .filter_map(|(name, value)| Some((name.clone(), value.as_f64()?)))
        .filter(|(_, value)| value.is_finite())
        .collect();

    let body = match raw.kind.as_str() {
        "run.start" => Body::RunStart {
            run_type: match raw.run_type.as_deref() {
                Some("eval") => RunType::Eval,
                _ => RunType::Agent,
            },
            solution: raw.solution.unwrap_or_else(|| "unknown".into()),
            title: raw.title.filter(|t| !t.trim().is_empty()),
            attrs: raw
                .attrs
                .iter()
                .map(|(key, value)| (key.clone(), as_text(value)))
                .collect(),
        },
        "run.end" => Body::RunEnd {
            status: raw.status.unwrap_or_else(|| "ok".into()),
            error: raw.error,
            // Shown in lists and legends, so keep it to one short line.
            outcome: raw
                .outcome
                .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|text| !text.is_empty())
                .map(|text| text.chars().take(MAX_OUTCOME_CHARS).collect()),
            outcome_level: Level::parse(raw.outcome_level.as_deref()),
        },
        "step" => Body::Step(StepEvent {
            name: raw.name.unwrap_or_else(|| "(unnamed)".into()),
            step_type: StepType::parse(raw.step_type.as_deref()),
            duration_ms: raw.duration_ms.filter(|d| d.is_finite()).unwrap_or(0.0).max(0.0),
            ok: raw.status.as_deref() != Some("error"),
            error: raw.error,
            span: raw.span,
            model: raw.model.filter(|model| !model.trim().is_empty()),
            request: raw.request.as_ref().and_then(Request::parse),
            input: raw.input.as_ref().map(as_text),
            output: raw.output.as_ref().map(as_text),
            metrics,
        }),
        "step.start" => Body::StepStart {
            span: raw.span.ok_or("step.start without span")?,
            name: raw.name.unwrap_or_else(|| "(unnamed)".into()),
            step_type: StepType::parse(raw.step_type.as_deref()),
        },
        "metric" => Body::Metric(metrics),
        "log" => Body::Log {
            level: raw.level.unwrap_or_else(|| "info".into()),
            message: raw.message.unwrap_or_default(),
        },
        "eval.case" => {
            let passed = raw.passed.ok_or("eval.case without passed")?;
            Body::EvalCase(CaseEvent {
                case: raw.case.ok_or("eval.case without case id")?,
                passed,
                score: raw
                    .score
                    .filter(|s| s.is_finite())
                    .unwrap_or(if passed { 1.0 } else { 0.0 })
                    .clamp(0.0, 1.0),
                input: raw.input.as_ref().map(as_text),
                expected: raw.expected.as_ref().map(as_text),
                output: raw.output.as_ref().map(as_text),
                error: raw.error,
                tags: raw.tags,
                // Used as group names, so keep each to one short line.
                failures: raw
                    .failures
                    .iter()
                    .map(|value| as_text(value).split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|text| !text.is_empty())
                    .map(|text| text.chars().take(MAX_FAILURE_CHARS).collect())
                    .take(MAX_FAILURES)
                    .collect(),
                metrics,
            })
        }
        "feedback" => Body::Feedback(FeedbackEvent {
            rating: match raw.rating.as_deref() {
                Some("good") => Some(Rating::Good),
                Some("bad") => Some(Rating::Bad),
                Some("none") | None => None,
                Some(other) => return Err(format!("feedback with unknown rating {other:?}")),
            },
            reason: one_short_line(raw.reason, MAX_REASON_CHARS),
            note: raw.note.map(|note| note.trim().to_string()).filter(|note| !note.is_empty()),
            dataset: one_short_line(raw.dataset, 80),
            case: raw.case,
        }),
        "prompt" => Body::Prompt {
            id: raw.id.ok_or("prompt without id")?,
            text: raw.text.unwrap_or_default(),
        },
        other => Body::Unknown(other.to_string()),
    };

    Ok(Event { ts, run: raw.run, body })
}

/// Strings as they are; any other JSON value as compact JSON (SPEC.md §5).
fn as_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(line: &str) -> Body {
        parse_line(line).unwrap().body
    }

    #[test]
    fn parses_the_spec_examples() {
        let e = parse_line(r#"{"v":1,"ts":"2026-12-16T21:54:03.120Z","run":"20261216-215403-k3f9","kind":"run.start","run_type":"agent","solution":"invoice-agent","title":"Process March invoices","attrs":{"model":"qwen3-coder"}}"#).unwrap();
        assert_eq!(e.run, "20261216-215403-k3f9");
        assert_eq!(e.ts.to_rfc3339(), "2026-12-16T21:54:03.120+00:00");
        match e.body {
            Body::RunStart { run_type, solution, title, attrs } => {
                assert_eq!(run_type, RunType::Agent);
                assert_eq!(solution, "invoice-agent");
                assert_eq!(title.as_deref(), Some("Process March invoices"));
                assert_eq!(attrs["model"], "qwen3-coder");
            }
            other => panic!("{other:?}"),
        }

        match body(r#"{"v":1,"ts":"2026-12-16T21:54:05.870Z","run":"r","kind":"step","name":"plan","step_type":"llm","duration_ms":2710,"status":"ok","input":"You are...","output":"1. List","metrics":{"input_tokens":812,"output_tokens":164,"cost_usd":0.0031}}"#) {
            Body::Step(step) => {
                assert_eq!(step.name, "plan");
                assert_eq!(step.step_type, StepType::Llm);
                assert_eq!(step.duration_ms, 2710.0);
                assert!(step.ok);
                assert_eq!(step.metrics["input_tokens"], 812.0);
                assert_eq!(step.output.as_deref(), Some("1. List"));
            }
            other => panic!("{other:?}"),
        }

        assert_eq!(
            body(r#"{"v":1,"ts":"2026-12-16T21:55:10.002Z","run":"r","kind":"run.end","status":"ok"}"#),
            Body::RunEnd { status: "ok".into(), error: None, outcome: None, outcome_level: None }
        );
        assert_eq!(
            body(r#"{"v":1,"ts":"2026-12-16T21:55:10.002Z","run":"r","kind":"run.end","status":"ok","outcome":"NEEDS_REVIEW","outcome_level":"warn"}"#),
            Body::RunEnd {
                status: "ok".into(),
                error: None,
                outcome: Some("NEEDS_REVIEW".into()),
                outcome_level: Some(Level::Warn),
            }
        );
        // Untidy outcomes are cleaned up; an unknown level is ignored.
        match body(r#"{"ts":"2026-12-16T21:55:10Z","run":"r","kind":"run.end","outcome":"  sent\n to   review ","outcome_level":"purple"}"#) {
            Body::RunEnd { outcome, outcome_level, .. } => {
                assert_eq!(outcome.as_deref(), Some("sent to review"));
                assert_eq!(outcome_level, None);
            }
            other => panic!("{other:?}"),
        }
        match body(&format!(
            r#"{{"ts":"2026-12-16T21:55:10Z","run":"r","kind":"run.end","outcome":"{}"}}"#,
            "x".repeat(200)
        )) {
            Body::RunEnd { outcome, .. } => assert_eq!(outcome.unwrap().len(), MAX_OUTCOME_CHARS),
            other => panic!("{other:?}"),
        }
        match body(r#"{"ts":"2026-12-16T21:55:10Z","run":"r","kind":"run.end","outcome":"   "}"#) {
            Body::RunEnd { outcome, .. } => assert_eq!(outcome, None),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            body(r#"{"v":1,"ts":"2026-12-16T21:54:03.160Z","run":"r","kind":"step.start","span":"s1","name":"plan","step_type":"llm"}"#),
            Body::StepStart { span: "s1".into(), name: "plan".into(), step_type: StepType::Llm }
        );
        match body(r#"{"v":1,"ts":"2026-12-16T21:54:06.000Z","run":"r","kind":"metric","metrics":{"queue_depth":14,"tokens_per_sec":38.2}}"#) {
            Body::Metric(m) => assert_eq!(m["tokens_per_sec"], 38.2),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            body(r#"{"v":1,"ts":"2026-12-16T21:54:06.310Z","run":"r","kind":"log","level":"warn","message":"No due date"}"#),
            Body::Log { level: "warn".into(), message: "No due date".into() }
        );
        match body(r#"{"v":1,"ts":"2026-12-16T22:10:41.500Z","run":"r","kind":"eval.case","case":"refund-policy-03","passed":true,"score":0.9,"input":"Can I?","expected":"Yes","output":"You can","tags":["policy"],"metrics":{"duration_ms":1840}}"#) {
            Body::EvalCase(case) => {
                assert_eq!(case.case, "refund-policy-03");
                assert!(case.passed);
                assert_eq!(case.score, 0.9);
                assert_eq!(case.tags, ["policy"]);
                assert_eq!(case.metrics["duration_ms"], 1840.0);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn tolerates_unknown_fields_and_kinds() {
        let line = r#"{"v":1,"ts":"2026-12-16T21:54:06Z","run":"r","kind":"future.thing","novel":{"a":[1,2]},"metrics":{"ok":1,"text":"skip me"}}"#;
        assert_eq!(body(line), Body::Unknown("future.thing".into()));
        let with_extra = r#"{"v":1,"ts":"2026-12-16T21:54:06Z","run":"r","kind":"log","level":"info","message":"hi","extra":true}"#;
        assert!(matches!(body(with_extra), Body::Log { .. }));
    }

    #[test]
    fn rejects_lines_that_cannot_be_used() {
        for bad in [
            "",
            "not json",
            r#"{"v":1,"ts":"2026-12-16T21:54:06Z","kind":"log"}"#, // no run
            r#"{"v":1,"ts":"yesterday","run":"r","kind":"log"}"#,
            r#"{"v":2,"ts":"2026-12-16T21:54:06Z","run":"r","kind":"log"}"#,
            r#"{"v":1,"ts":"2026-12-16T21:54:06Z","run":"","kind":"log"}"#,
            r#"{"v":1,"ts":"2026-12-16T21:54:06Z","run":"r","kind":"eval.case","case":"c"}"#,
            r#"{"v":1,"ts":"2026-12-16T21:54:06Z","run":"r","kind":"step.start","name":"x"}"#,
            r#"{"v":1,"ts":"2026-12-16T21:54:06Z","run":"r","kind":"step","name":"x""#, // cut off
        ] {
            assert!(parse_line(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn fills_defaults_for_loose_emitters() {
        match body(r#"{"ts":"2026-12-16T16:54:06-05:00","run":"r","kind":"step","status":"error","error":"boom","step_type":"weird","duration_ms":-5}"#) {
            Body::Step(step) => {
                assert_eq!(step.name, "(unnamed)");
                assert_eq!(step.step_type, StepType::Other);
                assert_eq!(step.duration_ms, 0.0);
                assert!(!step.ok);
            }
            other => panic!("{other:?}"),
        }
        // Timestamps with an offset are converted to UTC.
        let e = parse_line(r#"{"ts":"2026-12-16T16:54:06-05:00","run":"r","kind":"log"}"#).unwrap();
        assert_eq!(e.ts.to_rfc3339(), "2026-12-16T21:54:06+00:00");
    }

    #[test]
    fn eval_scores_default_from_passed_and_are_clamped() {
        let case = |extra: &str| match body(&format!(
            r#"{{"ts":"2026-12-16T21:54:06Z","run":"r","kind":"eval.case","case":"c"{extra}}}"#
        )) {
            Body::EvalCase(case) => case,
            other => panic!("{other:?}"),
        };
        assert_eq!(case(r#","passed":true"#).score, 1.0);
        assert_eq!(case(r#","passed":false"#).score, 0.0);
        assert_eq!(case(r#","passed":true,"score":7"#).score, 1.0);
        assert_eq!(case(r#","passed":false,"score":0.4"#).score, 0.4);
    }

    #[test]
    fn structured_text_fields_become_compact_json() {
        match body(r#"{"ts":"2026-12-16T21:54:06Z","run":"r","kind":"step","name":"read_file","step_type":"tool","duration_ms":3,"status":"ok","input":{"path":"a.txt","lines":10},"output":["x","y"]}"#) {
            Body::Step(step) => {
                assert_eq!(step.input.as_deref(), Some(r#"{"lines":10,"path":"a.txt"}"#));
                assert_eq!(step.output.as_deref(), Some(r#"["x","y"]"#));
            }
            other => panic!("{other:?}"),
        }
    }
}
