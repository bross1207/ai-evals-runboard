//! Live demo with no dependencies outside this project: writes a pretend
//! agent run to the default folder, slowly, so you can watch Runboard's
//! Live tab fill in. In one terminal run `cargo run`, in another:
//!
//!     cargo run --example demo_agent
//!     cargo run --example demo_agent -- --fast
//!
//! It is also a minimal Rust emitter for the format in SPEC.md.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::{json, Map, Value};

struct Run {
    id: String,
    file: Option<File>,
    spans: u32,
}

impl Run {
    fn start(solution: &str, title: &str, attrs: Value) -> Run {
        let now = Utc::now();
        let suffix = now.timestamp_subsec_nanos() % 0xffff;
        let id = format!("{}-{suffix:04x}", now.format("%Y%m%d-%H%M%S"));
        let folder = std::env::var_os("RUNBOARD_DIR")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|home| home.join(".runboard").join("runs")))
            .unwrap_or_else(|| PathBuf::from("."));
        // Reporting must never break the program: on failure, emit nothing.
        let file = std::fs::create_dir_all(&folder).ok().and_then(|_| {
            OpenOptions::new().create(true).append(true).open(folder.join(format!("{id}.jsonl"))).ok()
        });
        let mut run = Run { id, file, spans: 0 };
        run.emit("run.start", json!({"run_type": "agent", "solution": solution, "title": title, "attrs": attrs}));
        run
    }

    fn emit(&mut self, kind: &str, fields: Value) {
        let Some(file) = self.file.as_mut() else { return };
        let mut event = Map::new();
        event.insert("v".into(), json!(1));
        event.insert("ts".into(), json!(Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()));
        event.insert("run".into(), json!(self.id));
        event.insert("kind".into(), json!(kind));
        if let Value::Object(fields) = fields {
            event.extend(fields.into_iter().filter(|(_, value)| !value.is_null()));
        }
        // One write call per line, so readers never see half an event.
        let line = format!("{}\n", Value::Object(event));
        if file.write_all(line.as_bytes()).and_then(|_| file.flush()).is_err() {
            self.file = None;
        }
    }

    /// Announces a step, runs `work`, then reports how it went.
    fn step(
        &mut self,
        name: &str,
        step_type: &str,
        input: &str,
        work: impl FnOnce() -> Result<(String, Value), String>,
    ) {
        self.spans += 1;
        let span = format!("s{}", self.spans);
        self.emit("step.start", json!({"span": span, "name": name, "step_type": step_type}));
        let started = Instant::now();
        let result = work();
        let duration_ms = started.elapsed().as_secs_f64() * 1000.0;
        let (status, error, output, metrics) = match result {
            Ok((output, metrics)) => ("ok", Value::Null, json!(output), metrics),
            Err(message) => ("error", json!(message), Value::Null, Value::Null),
        };
        self.emit(
            "step",
            json!({"span": span, "name": name, "step_type": step_type, "duration_ms": duration_ms.round(),
                   "status": status, "error": error, "input": input, "output": output, "metrics": metrics}),
        );
    }
}

fn main() {
    let speed = if std::env::args().any(|arg| arg == "--fast") { 0.05 } else { 1.0 };
    let work = |seconds: f64| sleep(Duration::from_secs_f64(seconds * speed));

    let mut run = Run::start("rust-demo", "Triage failing tests", json!({"model": "demo-model"}));

    run.step("plan", "llm", "Find out why the nightly build is red.", || {
        work(2.2);
        Ok(("1. Read the test log\n2. Inspect each failure\n3. Propose fixes".into(),
            json!({"input_tokens": 700, "output_tokens": 130, "cost_usd": 0.0029})))
    });
    run.step("read_test_log", "tool", r#"{"path":"target/nightly.log"}"#, || {
        work(0.4);
        Ok(("7 failures".into(), Value::Null))
    });

    for n in 1..=7u32 {
        run.emit("metric", json!({"metrics": {"queue_depth": 8 - n, "tokens_per_sec": 30 + (n * 7) % 13}}));
        run.step("search_code", "retrieval", &format!("failure {n}"), || {
            work(0.3 + 0.1 * f64::from(n % 3));
            if n == 4 {
                return Err("index is still building".into());
            }
            Ok((format!("{} matching files", 1 + n % 4), Value::Null))
        });
        if n == 4 {
            run.emit("log", json!({"level": "warn", "message": "Search failed for failure 4; reading the file directly"}));
        }
        run.step("analyze_failure", "llm", &format!("Explain failure {n}"), || {
            work(1.2 + 0.4 * f64::from(n % 4));
            Ok((format!("Failure {n}: off-by-one in a loop bound"),
                json!({"input_tokens": 900 + 60 * n, "output_tokens": 140, "cost_usd": 0.0041})))
        });
    }

    run.step("write_report", "llm", "Summarize findings.", || {
        work(2.8);
        Ok(("6 of 7 failures share one cause; 1 needs a closer look.".into(),
            json!({"input_tokens": 2400, "output_tokens": 210, "cost_usd": 0.0098})))
    });
    run.emit("log", json!({"level": "info", "message": "Report written"}));
    // `outcome` is optional: how the run came out, in this solution's terms.
    run.emit("run.end", json!({"status": "ok", "outcome": "PARTIAL", "outcome_level": "warn"}));

    println!("Wrote run {}. Open Runboard to see it.", run.id);
}
