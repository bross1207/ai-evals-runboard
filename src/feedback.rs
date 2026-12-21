//! Writing a person's verdict on a run, and turning runs into eval cases.
//!
//! A rating is one `feedback` line appended to the run's own file (SPEC.md
//! §3.9), so it travels with the run and any other tool can read it. The
//! watcher picks the line up like any other event; nothing is kept only
//! in memory.
//!
//! "Add to eval set" appends a case to `datasets/<name>.jsonl` inside the
//! runs folder (SPEC.md §10): what the run was asked, what it answered,
//! what it should have answered, and why it was picked. That file is the
//! hand-off to a solution's own eval: Runboard collects the cases, the
//! solution decides how to score them.

use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde_json::{json, Value};

use crate::event::{Rating, MAX_REASON_CHARS};
use crate::store::Run;

fn now() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Appends one line to a file, creating it if needed. A single write of a
/// whole line, so a program appending to the same file can't split it.
fn append_line(path: &Path, value: &Value) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(format!("{value}\n").as_bytes())
}

fn run_file(folder: &Path, run: &str) -> std::io::Result<PathBuf> {
    let path = folder.join(format!("{run}.jsonl"));
    if path.is_file() {
        Ok(path)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} is not in this folder, so the rating has nowhere to go", path.display()),
        ))
    }
}

fn tidy(text: &str, max: usize) -> Option<String> {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!one_line.is_empty()).then(|| one_line.chars().take(max).collect())
}

/// Records a rating on a run. `rating` None withdraws the current one.
pub fn rate(folder: &Path, run: &str, rating: Option<Rating>, reason: &str, note: &str) -> std::io::Result<()> {
    let mut event = json!({
        "v": 1, "ts": now(), "run": run, "kind": "feedback",
        "rating": rating.map_or("none", Rating::label),
    });
    if rating.is_some() {
        if let Some(reason) = tidy(reason, MAX_REASON_CHARS) {
            event["reason"] = json!(reason);
        }
        if !note.trim().is_empty() {
            event["note"] = json!(note.trim());
        }
    }
    append_line(&run_file(folder, run)?, &event)
}

/// A dataset name as a file name: letters, digits, dash, underscore, dot.
pub fn dataset_file_name(name: &str) -> Option<String> {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' })
        .collect();
    let cleaned = cleaned.trim_matches(|c| c == '-' || c == '.').to_string();
    (!cleaned.is_empty()).then_some(cleaned)
}

pub fn datasets_folder(folder: &Path) -> PathBuf {
    folder.join("datasets")
}

/// The eval sets in the folder, by name, with how many cases each holds.
pub fn list_datasets(folder: &Path) -> Vec<(String, usize)> {
    let Ok(entries) = std::fs::read_dir(datasets_folder(folder)) else { return Vec::new() };
    let mut sets: Vec<(String, usize)> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .filter_map(|path| {
            let name = path.file_stem()?.to_str()?.to_string();
            let cases = std::fs::read_to_string(&path).ok()?.lines().filter(|line| !line.trim().is_empty()).count();
            Some((name, cases))
        })
        .collect();
    sets.sort();
    sets
}

/// What goes into an eval set alongside the run itself.
pub struct NewCase<'a> {
    pub dataset: &'a str,
    pub input: &'a str,
    /// What the answer should have been, in words. May be empty.
    pub expected: &'a str,
    /// Phrases a right answer has to contain, one per line.
    pub must_include: &'a str,
}

/// Adds the run to an eval set and notes that on the run. Returns the
/// path of the set's file.
pub fn promote(folder: &Path, run: &Run, case: &NewCase) -> std::io::Result<PathBuf> {
    let invalid = |message: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, message.to_string());
    let name = dataset_file_name(case.dataset).ok_or_else(|| invalid("Give the eval set a name."))?;
    if case.input.trim().is_empty() {
        return Err(invalid("The case needs an input: what the run was asked."));
    }
    let must_include: Vec<&str> = case.must_include.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    if case.expected.trim().is_empty() && must_include.is_empty() {
        return Err(invalid("Say what a right answer is: an expected answer, or phrases it must include."));
    }
    let directory = datasets_folder(folder);
    std::fs::create_dir_all(&directory)?;
    let path = directory.join(format!("{name}.jsonl"));

    let mut line = json!({
        "id": run.id,
        "added": now(),
        "solution": run.solution,
        "source_run": run.id,
        "input": case.input.trim(),
        "must_include": must_include,
    });
    if !case.expected.trim().is_empty() {
        line["expected"] = json!(case.expected.trim());
    }
    if let Some(output) = run.main_output() {
        line["output"] = json!(output);
    }
    if let Some(feedback) = &run.feedback {
        line["rating"] = json!(feedback.rating.label());
        if let Some(reason) = &feedback.reason {
            line["reason"] = json!(reason);
        }
        if let Some(note) = &feedback.note {
            line["note"] = json!(note);
        }
    }
    // The run's own settings (user, mode, model...) help reproduce the case.
    let attrs: serde_json::Map<String, Value> = run
        .attrs
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), "pid" | "host" | "emitter" | "git_sha"))
        .map(|(key, value)| (key.clone(), json!(value)))
        .collect();
    if !attrs.is_empty() {
        line["attrs"] = Value::Object(attrs);
    }
    append_line(&path, &line)?;
    append_line(
        &run_file(folder, &run.id)?,
        &json!({"v": 1, "ts": now(), "run": run.id, "kind": "feedback", "dataset": name, "case": run.id}),
    )?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::parse_line;
    use crate::store::Store;

    fn folder(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("runboard-feedback-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    const RUN: &str = r#"{"v":1,"ts":"2026-12-20T10:00:00Z","run":"r1","kind":"run.start","run_type":"agent","solution":"docs","title":"What torque?","attrs":{"user":"tech","pid":"42"}}
{"v":1,"ts":"2026-12-20T10:00:02Z","run":"r1","kind":"step","name":"answer","step_type":"llm","duration_ms":2000,"status":"ok","output":"465 N·m [1]"}
{"v":1,"ts":"2026-12-20T10:00:02Z","run":"r1","kind":"run.end","status":"ok","outcome":"ANSWERED","outcome_level":"good"}
"#;

    fn load(folder: &Path) -> Store {
        let mut store = Store::default();
        for line in std::fs::read_to_string(folder.join("r1.jsonl")).unwrap().lines() {
            store.apply(parse_line(line).unwrap());
        }
        store
    }

    #[test]
    fn a_rating_is_a_line_in_the_runs_own_file_and_the_latest_wins() {
        let dir = folder("rate");
        std::fs::write(dir.join("r1.jsonl"), RUN).unwrap();
        rate(&dir, "r1", Some(Rating::Bad), "  wrong   value ", "It quoted the withdrawn bulletin.\n").unwrap();
        let store = load(&dir);
        let run = &store.runs["r1"];
        let feedback = run.feedback.as_ref().unwrap();
        assert_eq!(feedback.rating, Rating::Bad);
        assert_eq!(feedback.reason.as_deref(), Some("wrong value"));
        assert_eq!(feedback.note.as_deref(), Some("It quoted the withdrawn bulletin."));
        // The run is still finished, two seconds long: feedback didn't touch that.
        assert_eq!(run.status().label(), "ok");
        assert_eq!(run.elapsed_s(Utc::now()), 2.0);

        rate(&dir, "r1", Some(Rating::Good), "", "").unwrap();
        assert_eq!(load(&dir).runs["r1"].feedback.as_ref().unwrap().rating, Rating::Good);
        rate(&dir, "r1", None, "ignored", "ignored").unwrap();
        assert_eq!(load(&dir).runs["r1"].feedback, None);
        assert!(rate(&dir, "missing", Some(Rating::Good), "", "").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn promoting_writes_a_case_and_marks_the_run() {
        let dir = folder("promote");
        std::fs::write(dir.join("r1.jsonl"), RUN).unwrap();
        rate(&dir, "r1", Some(Rating::Bad), "superseded value", "").unwrap();
        let store = load(&dir);
        let case = NewCase { dataset: "Torque questions!", input: "What torque?", expected: "450 N·m, per SB-2025-03", must_include: "450\n\n SB-2025-03 \n" };
        let path = promote(&dir, &store.runs["r1"], &case).unwrap();
        assert_eq!(path, dir.join("datasets").join("Torque-questions.jsonl"));
        let line: Value = serde_json::from_str(std::fs::read_to_string(&path).unwrap().lines().next().unwrap()).unwrap();
        assert_eq!(line["input"], "What torque?");
        assert_eq!(line["expected"], "450 N·m, per SB-2025-03");
        assert_eq!(line["must_include"], json!(["450", "SB-2025-03"]));
        assert_eq!(line["output"], "465 N·m [1]");
        assert_eq!(line["rating"], "bad");
        assert_eq!(line["reason"], "superseded value");
        assert_eq!(line["attrs"], json!({"user": "tech"}));
        assert_eq!(line["source_run"], "r1");

        let run = &load(&dir).runs["r1"];
        assert_eq!(run.promoted, [("Torque-questions".to_string(), "r1".to_string())]);
        // Being promoted did not wipe the rating.
        assert_eq!(run.feedback.as_ref().unwrap().rating, Rating::Bad);
        assert_eq!(list_datasets(&dir), [("Torque-questions".to_string(), 1)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_case_needs_a_name_an_input_and_a_definition_of_right() {
        let dir = folder("invalid");
        std::fs::write(dir.join("r1.jsonl"), RUN).unwrap();
        let store = load(&dir);
        let run = &store.runs["r1"];
        let case = |dataset, input, expected, must_include| NewCase { dataset, input, expected, must_include };
        assert!(promote(&dir, run, &case("  ", "q", "a", "")).is_err());
        assert!(promote(&dir, run, &case("set", " ", "a", "")).is_err());
        assert!(promote(&dir, run, &case("set", "q", "", " \n")).is_err());
        assert!(promote(&dir, run, &case("set", "q", "", "450")).is_ok());
        assert_eq!(dataset_file_name("../../etc/passwd").as_deref(), Some("etc-passwd"));
        assert_eq!(dataset_file_name("..."), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
