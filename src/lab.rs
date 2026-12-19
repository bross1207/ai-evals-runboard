//! The Lab: run a recorded model call again, with changes.
//!
//! This file holds everything except the screen: turning a recorded step
//! into an editable request, sending it to a model, reading the streamed
//! reply, and saving the attempt as a run so it shows up like any other.
//!
//! Only Ollama is supported for now. Adding another provider (Claude,
//! OpenAI, Copilot) means one more arm in `send` that turns a `LabRequest`
//! into that provider's HTTP call and feeds the same `LabEvent`s back.
//! Nothing else in the app needs to know which provider answered.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::{json, Map, Value};

use crate::event::StepEvent;
use crate::store::Run;

pub const DEFAULT_OLLAMA: &str = "http://localhost:11434";
/// Solution name the Lab's own runs are saved under.
pub const SOLUTION: &str = "prompt-lab";

/// A model call, ready to edit and send.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LabRequest {
    pub model: String,
    pub system: String,
    /// (role, text) in order, not counting the system prompt.
    pub messages: Vec<(String, String)>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u64>,
    /// Some(false) asks a thinking model to answer without its thinking phase.
    pub think: Option<bool>,
}

/// Where a Lab request came from, and how faithful a replay of it is.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Origin {
    pub run: String,
    pub run_title: String,
    pub step_name: String,
    pub output: Option<String>,
    /// Things the user should know before trusting a comparison.
    pub caveats: Vec<String>,
    /// The whole original request was recorded, so sending it unchanged
    /// repeats the original call exactly.
    pub exact: bool,
}

/// Builds an editable request from a recorded step.
pub fn from_step(run: &Run, step: &StepEvent) -> (LabRequest, Origin) {
    let mut request = LabRequest::default();
    let mut caveats = Vec::new();
    let number = |value: Option<&Value>| value.and_then(Value::as_f64);

    match &step.request {
        Some(recorded) => {
            let mut system = Vec::new();
            for message in &recorded.messages {
                if message.role == "system" {
                    system.push(message.content.as_str());
                } else {
                    request.messages.push((message.role.clone(), message.content.clone()));
                }
            }
            request.system = system.join("\n\n");
            request.temperature = number(recorded.params.get("temperature"));
            request.max_tokens = ["max_tokens", "num_predict", "max_completion_tokens"]
                .iter()
                .find_map(|key| recorded.params.get(*key).and_then(Value::as_u64));
            // How "no thinking" was asked for varies by API.
            let effort = recorded.params.get("reasoning_effort").and_then(Value::as_str);
            let think = recorded.params.get("think").and_then(Value::as_bool);
            if effort == Some("none") || think == Some(false) {
                request.think = Some(false);
            }
            request.model = recorded.model.clone().unwrap_or_default();
            if recorded.truncated {
                caveats.push("The recorded request was cut short, so this is not exactly what was sent.".into());
            }
            if recorded.images_omitted > 0 {
                caveats.push(format!(
                    "The original call had {} image(s), which are not recorded. The model will only see the text.",
                    recorded.images_omitted
                ));
            }
            if recorded.messages.iter().any(|m| m.prompt.is_some()) {
                caveats.push("A shared prompt this request refers to is missing from the run file.".into());
            }
        }
        None => {
            request.messages.push(("user".into(), step.input.clone().unwrap_or_default()));
            caveats.push(
                "This step did not record its full request, only its input. Add the system prompt by hand; \
                 see record_request in APP_INTEGRATION.md."
                    .into(),
            );
        }
    }
    if request.model.is_empty() {
        request.model = step.model.clone().or_else(|| run.attrs.get("model").cloned()).unwrap_or_default();
    }
    let origin = Origin {
        run: run.id.clone(),
        run_title: run.display_title().to_string(),
        step_name: step.name.clone(),
        output: step.output.clone(),
        caveats,
        exact: step.request.as_ref().is_some_and(|recorded| recorded.is_complete()),
    };
    (request, origin)
}

impl LabRequest {
    /// The body of an Ollama `/api/chat` call.
    pub fn ollama_body(&self) -> Value {
        let mut messages = Vec::new();
        if !self.system.trim().is_empty() {
            messages.push(json!({"role": "system", "content": self.system}));
        }
        for (role, content) in &self.messages {
            messages.push(json!({"role": role, "content": content}));
        }
        let mut options = Map::new();
        if let Some(temperature) = self.temperature {
            options.insert("temperature".into(), json!(temperature));
        }
        if let Some(max_tokens) = self.max_tokens {
            options.insert("num_predict".into(), json!(max_tokens));
        }
        let mut body = json!({"model": self.model, "messages": messages, "stream": true});
        if !options.is_empty() {
            body["options"] = Value::Object(options);
        }
        if let Some(think) = self.think {
            body["think"] = json!(think);
        }
        body
    }

    /// The request as Runboard's event format records one (SPEC.md §3.3).
    fn recorded(&self) -> Value {
        let mut messages = Vec::new();
        if !self.system.trim().is_empty() {
            messages.push(json!({"role": "system", "content": self.system}));
        }
        for (role, content) in &self.messages {
            messages.push(json!({"role": role, "content": content}));
        }
        let mut params = Map::new();
        if let Some(temperature) = self.temperature {
            params.insert("temperature".into(), json!(temperature));
        }
        if let Some(max_tokens) = self.max_tokens {
            params.insert("max_tokens".into(), json!(max_tokens));
        }
        if let Some(think) = self.think {
            params.insert("think".into(), json!(think));
        }
        json!({"model": self.model, "messages": messages, "params": params})
    }

    /// Why this can't be sent, if it can't.
    pub fn problem(&self) -> Option<&'static str> {
        if self.model.trim().is_empty() {
            Some("Choose a model.")
        } else if self.messages.iter().all(|(_, text)| text.trim().is_empty()) {
            Some("The request has no message text.")
        } else {
            None
        }
    }
}

/// What comes back while a request runs.
#[derive(Debug, Clone, PartialEq)]
pub enum LabEvent {
    /// A piece of the reply.
    Text(String),
    /// A piece of the model's thinking, shown apart from the reply.
    Thinking(String),
    /// The reply is complete.
    Done(Outcome),
    Failed(String),
}

/// Numbers for a finished reply.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Outcome {
    pub input_tokens: Option<f64>,
    pub output_tokens: Option<f64>,
    /// Generation speed as the server measured it.
    pub tokens_per_sec: Option<f64>,
    /// Seconds the server spent loading the model, if it had to.
    pub load_s: Option<f64>,
    /// Why generation stopped: "stop", "length", ...
    pub stop_reason: Option<String>,
    /// Filled in by `send`: time to the first piece of text, and in total.
    pub ttft_ms: Option<f64>,
    pub duration_ms: f64,
    pub cancelled: bool,
}

/// Reads one line of Ollama's streamed reply.
pub fn parse_ollama_line(line: &str) -> Vec<LabEvent> {
    let line = line.trim();
    if line.is_empty() {
        return Vec::new();
    }
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return vec![LabEvent::Failed(format!("Unreadable reply from the model server: {}", clip(line, 200)))];
    };
    if let Some(error) = value.get("error") {
        let text = error.as_str().map(str::to_string).unwrap_or_else(|| error.to_string());
        return vec![LabEvent::Failed(text)];
    }
    let mut events = Vec::new();
    let piece = |key: &str| {
        value.get("message").and_then(|m| m.get(key)).and_then(Value::as_str).filter(|t| !t.is_empty())
    };
    if let Some(thinking) = piece("thinking") {
        events.push(LabEvent::Thinking(thinking.to_string()));
    }
    if let Some(text) = piece("content") {
        events.push(LabEvent::Text(text.to_string()));
    }
    if value.get("done").and_then(Value::as_bool) == Some(true) {
        let number = |key: &str| value.get(key).and_then(Value::as_f64);
        // Durations are in nanoseconds.
        let speed = match (number("eval_count"), number("eval_duration")) {
            (Some(tokens), Some(nanos)) if nanos > 0.0 => Some(tokens / (nanos / 1e9)),
            _ => None,
        };
        events.push(LabEvent::Done(Outcome {
            input_tokens: number("prompt_eval_count"),
            output_tokens: number("eval_count"),
            tokens_per_sec: speed,
            load_s: number("load_duration").map(|nanos| nanos / 1e9).filter(|s| *s >= 0.05),
            stop_reason: value.get("done_reason").and_then(Value::as_str).map(str::to_string),
            ..Outcome::default()
        }));
    }
    events
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() > max {
        format!("{}…", text.chars().take(max).collect::<String>())
    } else {
        text.to_string()
    }
}

/// "localhost:11434", "http://host:1234/" and the like, as a base URL.
/// Empty means the default.
pub fn normalize_base_url(raw: &str) -> String {
    let raw = raw.trim().trim_end_matches('/');
    if raw.is_empty() {
        return DEFAULT_OLLAMA.to_string();
    }
    let (scheme, rest) = match raw.split_once("://") {
        Some((scheme, rest)) => (scheme, rest),
        None => ("http", raw),
    };
    let host = rest.split('/').next().unwrap_or("");
    let has_port = host.rsplit_once(':').is_some_and(|(_, port)| !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()));
    // OLLAMA_HOST is often 0.0.0.0, which a server listens on but a client can't call.
    let host = host.replacen("0.0.0.0", "127.0.0.1", 1);
    if has_port { format!("{scheme}://{host}") } else { format!("{scheme}://{host}:11434") }
}

/// The server address to start with: `OLLAMA_HOST` if set, else the default.
pub fn base_url_from_env() -> String {
    normalize_base_url(&std::env::var("OLLAMA_HOST").unwrap_or_default())
}

fn agent(total: Option<Duration>) -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(4)))
            .timeout_global(total)
            // Read error bodies ourselves; Ollama explains failures in JSON.
            .http_status_as_error(false)
            .build(),
    )
}

fn unreachable(base_url: &str, error: impl std::fmt::Display) -> String {
    format!("Could not reach the model server at {base_url}: {error}. Is Ollama running?")
}

/// A model the server has.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelInfo {
    pub name: String,
    /// Runs on Ollama's servers, not this machine: data leaves the computer
    /// and usage may be charged.
    pub cloud: bool,
}

/// Models that can answer a chat request, local ones first.
pub fn parse_models(tags_json: &str) -> Result<Vec<ModelInfo>, String> {
    let value: Value = serde_json::from_str(tags_json).map_err(|e| format!("unexpected model list: {e}"))?;
    let mut models: Vec<ModelInfo> = value
        .get("models")
        .and_then(Value::as_array)
        .ok_or("unexpected model list: no \"models\"")?
        .iter()
        .filter(|model| {
            // Older servers don't list capabilities; assume a model can chat.
            model.get("capabilities").and_then(Value::as_array).is_none_or(|caps| caps.iter().any(|c| c == "completion"))
        })
        .filter_map(|model| {
            Some(ModelInfo {
                name: model.get("name")?.as_str()?.to_string(),
                cloud: model.get("remote_host").is_some_and(|host| !host.is_null()),
            })
        })
        .collect();
    models.sort_by(|a, b| a.cloud.cmp(&b.cloud).then_with(|| a.name.cmp(&b.name)));
    Ok(models)
}

pub fn list_models(base_url: &str) -> Result<Vec<ModelInfo>, String> {
    let mut response = agent(Some(Duration::from_secs(6)))
        .get(format!("{base_url}/api/tags"))
        .call()
        .map_err(|e| unreachable(base_url, e))?;
    let text = response.body_mut().read_to_string().map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("The model server answered HTTP {}: {}", response.status().as_u16(), clip(&text, 200)));
    }
    parse_models(&text)
}

/// Sends the request and calls `on_event` as the reply arrives. Blocks
/// until the reply ends, fails, or `cancel` is set. Always ends with
/// exactly one `Done` or `Failed`.
pub fn send(base_url: &str, request: &LabRequest, cancel: &Arc<AtomicBool>, mut on_event: impl FnMut(LabEvent)) {
    let started = Instant::now();
    let response = agent(None)
        .post(format!("{base_url}/api/chat"))
        .header("Content-Type", "application/json")
        .send(request.ollama_body().to_string());
    let mut response = match response {
        Ok(response) => response,
        Err(error) => return on_event(LabEvent::Failed(unreachable(base_url, error))),
    };
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let body = response.body_mut().read_to_string().unwrap_or_default();
        // Ollama's errors are {"error": "..."}; show the message itself.
        let message = match parse_ollama_line(&body).into_iter().next() {
            Some(LabEvent::Failed(message)) => message,
            _ => clip(&body, 300),
        };
        return on_event(LabEvent::Failed(format!("The model server refused the request (HTTP {status}): {message}")));
    }

    let mut reader = BufReader::new(response.into_body().into_reader());
    let mut first_text: Option<Instant> = None;
    let mut line = String::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            // Dropping the reader closes the connection, which stops the model.
            return on_event(LabEvent::Done(Outcome {
                ttft_ms: first_text.map(|at| (at - started).as_secs_f64() * 1000.0),
                duration_ms: started.elapsed().as_secs_f64() * 1000.0,
                cancelled: true,
                ..Outcome::default()
            }));
        }
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return on_event(LabEvent::Failed("The model server closed the connection before finishing.".into())),
            Ok(_) => {}
            Err(error) => return on_event(LabEvent::Failed(format!("Lost the connection to the model server: {error}"))),
        }
        for event in parse_ollama_line(&line) {
            match event {
                LabEvent::Text(_) if first_text.is_none() => {
                    first_text = Some(Instant::now());
                    on_event(event);
                }
                LabEvent::Done(mut outcome) => {
                    outcome.ttft_ms = first_text.map(|at| (at - started).as_secs_f64() * 1000.0);
                    outcome.duration_ms = started.elapsed().as_secs_f64() * 1000.0;
                    return on_event(LabEvent::Done(outcome));
                }
                LabEvent::Failed(message) => return on_event(LabEvent::Failed(message)),
                other => on_event(other),
            }
        }
    }
}

/// A finished attempt, to be saved as a run.
#[derive(Debug, Clone, PartialEq)]
pub struct Attempt<'a> {
    pub request: &'a LabRequest,
    pub origin: &'a Origin,
    pub output: &'a str,
    /// Ok with the numbers, or the error message.
    pub result: Result<&'a Outcome, &'a str>,
    pub host: Option<&'a str>,
}

/// Saves an attempt as a run file in `folder`, in the same event format
/// every other run uses, and returns the new run's id. The title is the
/// same for every attempt at one step, so Compare lines attempts up.
pub fn save_attempt(folder: &Path, attempt: &Attempt) -> std::io::Result<String> {
    let now = Utc::now();
    let id = format!("{}-{:04x}", now.format("%Y%m%d-%H%M%S"), now.timestamp_subsec_nanos() % 0xffff);
    let stamp = |offset_ms: f64| {
        (now - chrono::Duration::milliseconds(offset_ms as i64)).format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
    };
    let (duration_ms, metrics, status, error, outcome) = match attempt.result {
        Ok(outcome) => {
            let mut metrics: BTreeMap<&str, f64> = BTreeMap::new();
            let pairs = [
                ("input_tokens", outcome.input_tokens),
                ("output_tokens", outcome.output_tokens),
                ("tokens_per_sec", outcome.tokens_per_sec.map(|v| (v * 10.0).round() / 10.0)),
                ("ttft_ms", outcome.ttft_ms.map(f64::round)),
            ];
            for (name, value) in pairs {
                metrics.extend(value.map(|v| (name, v)));
            }
            let label = if outcome.cancelled { Some(("STOPPED", "warn")) } else { None };
            (outcome.duration_ms, metrics, "ok", None, label)
        }
        Err(message) => (0.0, BTreeMap::new(), "error", Some(message.to_string()), None),
    };
    let request = attempt.request;
    let mut attrs = json!({
        "model": request.model,
        "source_run": attempt.origin.run,
        "source_step": attempt.origin.step_name,
        "emitter": "runboard-lab/1",
        "pid": std::process::id(),
    });
    if let Some(host) = attempt.host {
        attrs["host"] = json!(host);
    }
    let last_user = request.messages.iter().rev().find(|(role, _)| role == "user").map(|(_, text)| clip(text, 16_000));
    let mut end = json!({"status": status});
    if let Some(error) = &error {
        end["error"] = json!(error);
    }
    if let Some((label, level)) = outcome {
        end["outcome"] = json!(label);
        end["outcome_level"] = json!(level);
    }
    let mut step = json!({
        "name": attempt.origin.step_name, "step_type": "llm", "model": request.model,
        "duration_ms": duration_ms.round(), "status": status, "request": request.recorded(), "metrics": metrics,
    });
    if let Some(input) = last_user {
        step["input"] = json!(input);
    }
    if !attempt.output.is_empty() {
        step["output"] = json!(clip(attempt.output, 16_000));
    }
    if let Some(error) = &error {
        step["error"] = json!(error);
    }

    let events = [
        (stamp(duration_ms), "run.start", json!({
            "run_type": "agent", "solution": SOLUTION,
            "title": format!("{} · {}", attempt.origin.step_name, attempt.origin.run_title),
            "attrs": attrs,
        })),
        (stamp(0.0), "step", step),
        (stamp(0.0), "run.end", end),
    ];
    std::fs::create_dir_all(folder)?;
    let mut text = String::new();
    for (ts, kind, fields) in events {
        let mut event = Map::new();
        event.insert("v".into(), json!(1));
        event.insert("ts".into(), json!(ts));
        event.insert("run".into(), json!(id));
        event.insert("kind".into(), json!(kind));
        if let Value::Object(fields) = fields {
            event.extend(fields);
        }
        text.push_str(&Value::Object(event).to_string());
        text.push('\n');
    }
    // One write, so the watcher never sees half a run.
    std::fs::File::create(folder.join(format!("{id}.jsonl")))?.write_all(text.as_bytes())?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::parse_line;
    use crate::store::Store;
    use std::io::Read;
    use std::net::TcpListener;

    fn run_with(step_json: &str) -> Store {
        let lines = [
            r#"{"v":1,"ts":"2026-12-16T21:00:00Z","run":"r1","kind":"run.start","run_type":"agent","solution":"inv","title":"inv-8.pdf","attrs":{"model":"run-model"}}"#.to_string(),
            r#"{"v":1,"ts":"2026-12-16T21:00:00Z","run":"r1","kind":"prompt","id":"p1","text":"You extract invoices."}"#.to_string(),
            format!(r#"{{"v":1,"ts":"2026-12-16T21:00:05Z","run":"r1","kind":"step","name":"first_read","step_type":"llm","duration_ms":5,"status":"ok","input":"just the input","output":"{{\"tax\":1}}"{step_json}}}"#),
        ];
        let mut store = Store::default();
        for line in &lines {
            store.apply(parse_line(line).unwrap());
        }
        store
    }

    #[test]
    fn a_recorded_request_becomes_an_editable_one() {
        let store = run_with(r#","model":"qwen3.8:27b","request":{"model":"qwen3.8:27b","messages":[{"role":"system","prompt":"p1"},{"role":"user","content":"Extract:\npage text"},{"role":"assistant","content":"{}"},{"role":"user","content":"fix it"}],"params":{"temperature":0.0,"max_tokens":4096,"reasoning_effort":"none"}}"#);
        let run = &store.runs["r1"];
        let (request, origin) = from_step(run, &run.steps[0].event);
        assert_eq!(request.model, "qwen3.8:27b");
        assert_eq!(request.system, "You extract invoices.");
        assert_eq!(request.messages.len(), 3);
        assert_eq!(request.messages[0], ("user".to_string(), "Extract:\npage text".to_string()));
        assert_eq!((request.temperature, request.max_tokens, request.think), (Some(0.0), Some(4096), Some(false)));
        assert_eq!((origin.run.as_str(), origin.step_name.as_str(), origin.run_title.as_str()), ("r1", "first_read", "inv-8.pdf"));
        assert_eq!(origin.output.as_deref(), Some(r#"{"tax":1}"#));
        assert!(origin.caveats.is_empty() && origin.exact && request.problem().is_none());

        let body = request.ollama_body();
        assert_eq!(body["messages"][0], json!({"role": "system", "content": "You extract invoices."}));
        assert_eq!(body["messages"].as_array().unwrap().len(), 4);
        assert_eq!(body["options"], json!({"temperature": 0.0, "num_predict": 4096}));
        assert_eq!((body["stream"].clone(), body["think"].clone()), (json!(true), json!(false)));
    }

    #[test]
    fn a_step_without_a_request_falls_back_to_its_input() {
        let store = run_with("");
        let run = &store.runs["r1"];
        let (request, origin) = from_step(run, &run.steps[0].event);
        assert_eq!(request.messages, [("user".to_string(), "just the input".to_string())]);
        assert_eq!(request.model, "run-model"); // from the run, as the step names none
        assert!(request.system.is_empty() && request.think.is_none());
        assert!(origin.caveats[0].contains("did not record its full request") && !origin.exact);
        // No options or think field unless they were set.
        let body = request.ollama_body();
        assert!(body.get("options").is_none() && body.get("think").is_none());
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);

        let images = run_with(r#","request":{"messages":[{"role":"user","content":"x"}],"images_omitted":2,"truncated":true}"#);
        let run = &images.runs["r1"];
        let (_, origin) = from_step(run, &run.steps[0].event);
        assert_eq!(origin.caveats.len(), 2);

        assert_eq!(LabRequest::default().problem(), Some("Choose a model."));
        let empty = LabRequest { model: "m".into(), messages: vec![("user".into(), "  ".into())], ..Default::default() };
        assert_eq!(empty.problem(), Some("The request has no message text."));
    }

    // Lines captured from Ollama 0.40.23.
    const CHUNK: &str = r#"{"model":"qwen3.8:27b","created_at":"2026-12-17T16:20:41.502Z","message":{"role":"assistant","content":"Hel"},"done":false}"#;
    const FINAL: &str = r#"{"model":"qwen3.8:27b","created_at":"2026-12-17T16:20:42.1Z","message":{"role":"assistant","content":""},"done":true,"done_reason":"stop","total_duration":1403000000,"load_duration":31000000,"prompt_eval_count":21,"prompt_eval_duration":310000000,"eval_count":12,"eval_duration":400000000}"#;

    #[test]
    fn reads_the_streamed_reply() {
        assert_eq!(parse_ollama_line(CHUNK), [LabEvent::Text("Hel".into())]);
        match &parse_ollama_line(FINAL)[..] {
            [LabEvent::Done(outcome)] => {
                assert_eq!((outcome.input_tokens, outcome.output_tokens), (Some(21.0), Some(12.0)));
                assert!((outcome.tokens_per_sec.unwrap() - 30.0).abs() < 1e-9);
                assert_eq!(outcome.stop_reason.as_deref(), Some("stop"));
                assert_eq!(outcome.load_s, None); // 31 ms isn't worth mentioning
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            parse_ollama_line(r#"{"message":{"role":"assistant","content":"","thinking":"hmm"},"done":false}"#),
            [LabEvent::Thinking("hmm".into())]
        );
        assert_eq!(
            parse_ollama_line(r#"{"error":"model 'nope' not found"}"#),
            [LabEvent::Failed("model 'nope' not found".into())]
        );
        assert!(parse_ollama_line("  ").is_empty());
        assert!(matches!(&parse_ollama_line("<html>")[..], [LabEvent::Failed(m)] if m.contains("Unreadable")));
    }

    #[test]
    fn normalizes_server_addresses() {
        assert_eq!(normalize_base_url(""), "http://localhost:11434");
        assert_eq!(normalize_base_url("localhost"), "http://localhost:11434");
        assert_eq!(normalize_base_url("127.0.0.1:11435"), "http://127.0.0.1:11435");
        assert_eq!(normalize_base_url("http://box:8080/"), "http://box:8080");
        assert_eq!(normalize_base_url("https://example.com/v1"), "https://example.com:11434");
        assert_eq!(normalize_base_url("0.0.0.0:11434"), "http://127.0.0.1:11434");
    }

    #[test]
    fn lists_chat_models_local_first() {
        // Captured from Ollama 0.40.23: a local model, an embedding model, a cloud model.
        let tags = r#"{"models":[{"name":"glm-5.2:cloud","remote_model":"glm-5.2","remote_host":"https://ollama.com","capabilities":["thinking","completion","tools"]},{"name":"qwen3.8:27b","capabilities":["completion","vision","tools","thinking"]},{"name":"nomic-embed-text:latest","capabilities":["embedding"]},{"name":"old-server-model"}]}"#;
        let models = parse_models(tags).unwrap();
        let shown: Vec<(&str, bool)> = models.iter().map(|m| (m.name.as_str(), m.cloud)).collect();
        assert_eq!(shown, [("old-server-model", false), ("qwen3.8:27b", false), ("glm-5.2:cloud", true)]);
        assert!(parse_models("{}").is_err() && parse_models("nope").is_err());
    }

    /// A stand-in server: answers one request with `reply`, sent in two
    /// pieces with a pause between, and reports the body it was sent.
    fn fake_server(status: &str, reply: &'static str, pause_ms: u64) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let status = status.to_string();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut received = Vec::new();
            let mut buffer = [0u8; 4096];
            // Read the headers, then as much body as Content-Length says.
            let body = loop {
                let n = socket.read(&mut buffer).unwrap();
                received.extend_from_slice(&buffer[..n]);
                let text = String::from_utf8_lossy(&received).to_string();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                        .unwrap_or(0);
                    if body.len() >= length {
                        break body.to_string();
                    }
                }
                if n == 0 {
                    break String::new();
                }
            };
            let _ = socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n").as_bytes());
            let half = reply.len() / 2;
            let cut = (0..=half).rev().find(|i| reply.is_char_boundary(*i) && reply[..*i].ends_with('\n')).unwrap_or(0);
            let _ = socket.write_all(reply[..cut].as_bytes());
            let _ = socket.flush();
            std::thread::sleep(Duration::from_millis(pause_ms));
            let _ = socket.write_all(reply[cut..].as_bytes());
            body
        });
        (address, handle)
    }

    fn request() -> LabRequest {
        LabRequest { model: "qwen".into(), messages: vec![("user".into(), "hi".into())], ..Default::default() }
    }

    fn collect(base_url: &str, cancel: &Arc<AtomicBool>) -> Vec<LabEvent> {
        let mut events = Vec::new();
        send(base_url, &request(), cancel, |event| events.push(event));
        events
    }

    const REPLY: &str = "{\"message\":{\"content\":\"Hel\"},\"done\":false}\n{\"message\":{\"content\":\"lo\"},\"done\":false}\n{\"message\":{\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":5,\"eval_count\":2,\"eval_duration\":100000000}\n";

    #[test]
    fn sends_a_request_and_streams_the_reply() {
        let (address, server) = fake_server("200 OK", REPLY, 60);
        let events = collect(&address, &Arc::new(AtomicBool::new(false)));
        let sent: Value = serde_json::from_str(&server.join().unwrap()).unwrap();
        assert_eq!((sent["model"].clone(), sent["stream"].clone()), (json!("qwen"), json!(true)));
        assert_eq!(sent["messages"], json!([{"role": "user", "content": "hi"}]));

        assert_eq!(events[..2], [LabEvent::Text("Hel".into()), LabEvent::Text("lo".into())]);
        match &events[2] {
            LabEvent::Done(outcome) => {
                assert_eq!((outcome.output_tokens, outcome.tokens_per_sec), (Some(2.0), Some(20.0)));
                assert!(!outcome.cancelled);
                let (first, total) = (outcome.ttft_ms.unwrap(), outcome.duration_ms);
                assert!(first > 0.0 && total >= first, "ttft {first}, total {total}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(events.len(), 3);
    }

    #[test]
    fn server_errors_and_dropped_connections_are_reported() {
        let (address, server) = fake_server("404 Not Found", "{\"error\":\"model 'qwen' not found\"}\n", 0);
        let events = collect(&address, &Arc::new(AtomicBool::new(false)));
        server.join().unwrap();
        assert!(matches!(&events[..], [LabEvent::Failed(m)] if m.contains("HTTP 404") && m.contains("model 'qwen' not found")), "{events:?}");

        // The stream ends without a "done" line.
        let (address, server) = fake_server("200 OK", "{\"message\":{\"content\":\"Hel\"},\"done\":false}\n", 0);
        let events = collect(&address, &Arc::new(AtomicBool::new(false)));
        server.join().unwrap();
        assert_eq!(events[0], LabEvent::Text("Hel".into()));
        assert!(matches!(&events[1], LabEvent::Failed(m) if m.contains("before finishing")));

        // Nothing listening.
        let events = collect("http://127.0.0.1:9", &Arc::new(AtomicBool::new(false)));
        assert!(matches!(&events[..], [LabEvent::Failed(m)] if m.contains("Could not reach") && m.contains("Is Ollama running")));
    }

    #[test]
    fn a_request_can_be_stopped() {
        let (address, server) = fake_server("200 OK", REPLY, 400);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut events = Vec::new();
        let flag = cancel.clone();
        send(&address, &request(), &cancel, |event| {
            flag.store(true, Ordering::Relaxed); // stop as soon as anything arrives
            events.push(event);
        });
        assert_eq!(events[0], LabEvent::Text("Hel".into()));
        assert!(matches!(events.last(), Some(LabEvent::Done(outcome)) if outcome.cancelled), "{events:?}");
        let _ = server.join();
    }

    #[test]
    fn an_attempt_is_saved_as_a_run_anyone_can_read() {
        let folder = std::env::temp_dir().join(format!("runboard-lab-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let request = LabRequest {
            model: "qwen3.8:27b".into(),
            system: "Be brief.".into(),
            messages: vec![("user".into(), "hi".into())],
            temperature: Some(0.2),
            max_tokens: Some(64),
            think: Some(false),
        };
        let origin = Origin { run: "r1".into(), run_title: "inv-8.pdf".into(), step_name: "first_read".into(), ..Default::default() };
        let outcome = Outcome {
            input_tokens: Some(21.0),
            output_tokens: Some(12.0),
            tokens_per_sec: Some(30.04),
            ttft_ms: Some(312.4),
            duration_ms: 1400.0,
            ..Default::default()
        };
        let ok = Attempt { request: &request, origin: &origin, output: "Hello", result: Ok(&outcome), host: Some("mac") };
        let id = save_attempt(&folder, &ok).unwrap();
        let failed = Attempt { output: "", result: Err("model not found"), host: None, ..ok.clone() };
        std::thread::sleep(Duration::from_millis(1100)); // ids are per second
        let failed_id = save_attempt(&folder, &failed).unwrap();
        assert_ne!(id, failed_id);

        let mut store = Store::default();
        for run_id in [&id, &failed_id] {
            for line in std::fs::read_to_string(folder.join(format!("{run_id}.jsonl"))).unwrap().lines() {
                store.apply(parse_line(line).unwrap());
            }
        }
        assert_eq!((store.bad_lines, store.unknown_events), (0, 0));
        let run = &store.runs[&id];
        assert_eq!((run.solution.as_str(), run.display_title()), (SOLUTION, "first_read · inv-8.pdf"));
        assert_eq!((run.attrs["source_run"].as_str(), run.attrs["host"].as_str()), ("r1", "mac"));
        assert_eq!(run.status(), crate::store::Status::Ok);
        let step = &run.steps[0].event;
        assert_eq!((step.name.as_str(), step.output.as_deref(), step.model.as_deref()), ("first_read", Some("Hello"), Some("qwen3.8:27b")));
        assert_eq!((step.metrics["tokens_per_sec"], step.metrics["ttft_ms"], step.duration_ms), (30.0, 312.0, 1400.0));
        // The saved request can be opened in the Lab again, unchanged.
        let (again, _) = from_step(run, step);
        assert_eq!(again, request);

        let failed_run = &store.runs[&failed_id];
        assert_eq!(failed_run.status(), crate::store::Status::Error);
        assert_eq!(failed_run.steps[0].event.error.as_deref(), Some("model not found"));
        // Both attempts share a title, so Compare pairs them.
        assert_eq!(crate::diff::previous_run_of_same_input(store.runs.values(), failed_run).map(|r| r.id.clone()), Some(id));
        let _ = std::fs::remove_dir_all(&folder);
    }
}
