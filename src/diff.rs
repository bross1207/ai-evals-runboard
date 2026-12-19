//! Comparing two things: lines of text, the fields of two JSON values, and
//! the steps of two runs. No UI code here.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::store::{Run, Step};

/// One element of an alignment between two sequences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// In both: index in the first, index in the second.
    Both(usize, usize),
    /// Only in the first.
    First(usize),
    /// Only in the second.
    Second(usize),
}

/// Above this many cell comparisons the alignment isn't attempted, so a
/// pair of huge texts can't freeze the window.
const MAX_CELLS: usize = 4_000_000;

/// Lines up two sequences by their longest common subsequence: the
/// largest set of equal elements that appear in the same order in both.
pub fn align<T: PartialEq>(first: &[T], second: &[T]) -> Vec<Op> {
    let (n, m) = (first.len(), second.len());
    if n.saturating_mul(m) > MAX_CELLS {
        // Too big to line up: report it as "all of this, then all of that".
        return (0..n).map(Op::First).chain((0..m).map(Op::Second)).collect();
    }
    // lengths[i][j] = length of the common subsequence of first[i..] and second[j..]
    let mut lengths = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lengths[i][j] = if first[i] == second[j] {
                lengths[i + 1][j + 1] + 1
            } else {
                lengths[i + 1][j].max(lengths[i][j + 1])
            };
        }
    }
    let mut ops = Vec::with_capacity(n.max(m));
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if first[i] == second[j] {
            ops.push(Op::Both(i, j));
            i += 1;
            j += 1;
        } else if lengths[i + 1][j] >= lengths[i][j + 1] {
            ops.push(Op::First(i));
            i += 1;
        } else {
            ops.push(Op::Second(j));
            j += 1;
        }
    }
    ops.extend((i..n).map(Op::First));
    ops.extend((j..m).map(Op::Second));
    ops
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Same,
    /// Only in the old text.
    Removed,
    /// Only in the new text.
    Added,
}

/// What changed, line by line, going from `old` to `new`.
pub fn line_diff<'a>(old: &'a str, new: &'a str) -> Vec<(LineKind, &'a str)> {
    let (old_lines, new_lines): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    align(&old_lines, &new_lines)
        .into_iter()
        .map(|op| match op {
            Op::Both(i, _) => (LineKind::Same, old_lines[i]),
            Op::First(i) => (LineKind::Removed, old_lines[i]),
            Op::Second(j) => (LineKind::Added, new_lines[j]),
        })
        .collect()
}

/// One field that differs between two JSON values. A side is None when the
/// field doesn't exist there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldChange {
    /// Where the field is, e.g. `invoice.line_items[2].amount`.
    pub path: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

/// The fields that differ between two JSON objects or arrays, by path.
/// None when either text isn't one, in which case compare them as text.
pub fn json_diff(old: &str, new: &str) -> Option<Vec<FieldChange>> {
    let parse = |text: &str| {
        serde_json::from_str::<Value>(text).ok().filter(|value| value.is_object() || value.is_array())
    };
    let (old, new) = (parse(old)?, parse(new)?);
    let (mut old_fields, mut new_fields) = (BTreeMap::new(), BTreeMap::new());
    flatten(&old, String::new(), &mut old_fields);
    flatten(&new, String::new(), &mut new_fields);

    let mut changes = Vec::new();
    for (path, old_value) in &old_fields {
        let new_value = new_fields.get(path);
        if new_value != Some(old_value) {
            changes.push(FieldChange { path: path.clone(), old: Some(old_value.clone()), new: new_value.cloned() });
        }
    }
    for (path, new_value) in &new_fields {
        if !old_fields.contains_key(path) {
            changes.push(FieldChange { path: path.clone(), old: None, new: Some(new_value.clone()) });
        }
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    Some(changes)
}

/// Lists every leaf of a JSON value under its path.
fn flatten(value: &Value, path: String, out: &mut BTreeMap<String, String>) {
    match value {
        Value::Object(map) if !map.is_empty() => {
            for (key, child) in map {
                let child_path = if path.is_empty() { key.clone() } else { format!("{path}.{key}") };
                flatten(child, child_path, out);
            }
        }
        Value::Array(items) if !items.is_empty() => {
            for (index, child) in items.iter().enumerate() {
                flatten(child, format!("{path}[{index}]"), out);
            }
        }
        Value::String(text) => {
            out.insert(path, text.clone());
        }
        // Numbers, booleans, null, and empty objects and arrays.
        other => {
            out.insert(path, other.to_string());
        }
    }
}

/// A step of one run next to the matching step of the other.
#[derive(Debug, Clone, Copy)]
pub struct StepPair<'a> {
    pub this: Option<&'a Step>,
    pub other: Option<&'a Step>,
}

impl<'a> StepPair<'a> {
    pub fn name(&self) -> &'a str {
        self.this.or(self.other).map_or("", |step| step.event.name.as_str())
    }

    /// Whether the two steps produced the same output. None unless both exist.
    pub fn same_output(&self) -> Option<bool> {
        Some(self.this?.event.output == self.other?.event.output)
    }

    /// Seconds this run's step took beyond the other's.
    pub fn extra_ms(&self) -> Option<f64> {
        Some(self.this?.event.duration_ms - self.other?.event.duration_ms)
    }
}

/// Matches the steps of two runs by name, in order. A run that repaired
/// once and one that didn't line up on the steps they share, with the
/// extra step shown on its own row.
pub fn align_steps<'a>(this: &'a [Step], other: &'a [Step]) -> Vec<StepPair<'a>> {
    let names = |steps: &'a [Step]| -> Vec<&'a str> { steps.iter().map(|s| s.event.name.as_str()).collect() };
    // "Old to new": the other run is the reference, this run is what changed.
    align(&names(other), &names(this))
        .into_iter()
        .map(|op| match op {
            Op::Both(i, j) => StepPair { this: Some(&this[j]), other: Some(&other[i]) },
            Op::First(i) => StepPair { this: None, other: Some(&other[i]) },
            Op::Second(j) => StepPair { this: Some(&this[j]), other: None },
        })
        .collect()
}

/// Run attributes that differ: (name, this run's value, the other's).
/// The process id always differs and says nothing, so it is left out.
pub fn attr_changes(this: &Run, other: &Run) -> Vec<(String, Option<String>, Option<String>)> {
    let mut keys: Vec<&String> = this.attrs.keys().chain(other.attrs.keys()).filter(|key| *key != "pid").collect();
    keys.sort_unstable();
    keys.dedup();
    keys.into_iter()
        .filter(|key| this.attrs.get(*key) != other.attrs.get(*key))
        .map(|key| (key.clone(), this.attrs.get(key).cloned(), other.attrs.get(key).cloned()))
        .collect()
}

/// The run to compare with by default: the most recent earlier run of the
/// same solution with the same title (the same document, the same task).
pub fn previous_run_of_same_input<'a>(runs: impl Iterator<Item = &'a Run>, run: &Run) -> Option<&'a Run> {
    let title = run.title.as_deref()?;
    runs.filter(|other| {
        other.id != run.id
            && other.solution == run.solution
            && other.title.as_deref() == Some(title)
            && other.run_type() == run.run_type()
            && other.started <= run.started
    })
    .max_by(|a, b| a.started.cmp(&b.started).then_with(|| a.id.cmp(&b.id)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::parse_line;
    use crate::store::Store;

    #[test]
    fn aligns_sequences_on_what_they_share() {
        let ops = align(&["a", "b", "c", "d"], &["a", "c", "x", "d"]);
        assert_eq!(ops, [Op::Both(0, 0), Op::First(1), Op::Both(2, 1), Op::Second(2), Op::Both(3, 3)]);
        assert_eq!(align::<&str>(&[], &[]), []);
        assert_eq!(align(&["a"], &[]), [Op::First(0)]);
        assert_eq!(align(&[], &["a", "b"]), [Op::Second(0), Op::Second(1)]);
        assert_eq!(align(&["a", "a"], &["a"]), [Op::Both(0, 0), Op::First(1)]);
        // Nothing in common: everything from the first, then the second.
        assert_eq!(align(&[1, 2], &[3]), [Op::First(0), Op::First(1), Op::Second(0)]);
    }

    #[test]
    fn huge_inputs_fall_back_without_aligning() {
        let big: Vec<u32> = (0..3000).collect();
        let ops = align(&big, &big);
        assert_eq!(ops.len(), 6000);
        assert_eq!((ops[0], ops[3000]), (Op::First(0), Op::Second(0)));
    }

    #[test]
    fn diffs_text_by_line() {
        let diff = line_diff("total: 10\ntax: 2\ndone", "total: 10\ntax: 3\nnote\ndone");
        assert_eq!(
            diff,
            [
                (LineKind::Same, "total: 10"),
                (LineKind::Removed, "tax: 2"),
                (LineKind::Added, "tax: 3"),
                (LineKind::Added, "note"),
                (LineKind::Same, "done"),
            ]
        );
        assert!(line_diff("same", "same").iter().all(|(kind, _)| *kind == LineKind::Same));
        assert_eq!(line_diff("", "new"), [(LineKind::Added, "new")]);
    }

    #[test]
    fn diffs_json_by_field() {
        let old = r#"{"vendor":"Acme","tax":252.0,"terms":null,"lines":[{"amount":10},{"amount":20}],"po":"A1"}"#;
        let new = r#"{"vendor":"Acme","tax":270.0,"terms":"net 30","lines":[{"amount":10},{"amount":25},{"amount":5}],"extra":{}}"#;
        let changes = json_diff(old, new).unwrap();
        let shown: Vec<(&str, Option<&str>, Option<&str>)> =
            changes.iter().map(|c| (c.path.as_str(), c.old.as_deref(), c.new.as_deref())).collect();
        assert_eq!(
            shown,
            [
                ("extra", None, Some("{}")),
                ("lines[1].amount", Some("20"), Some("25")),
                ("lines[2].amount", None, Some("5")),
                ("po", Some("A1"), None),
                ("tax", Some("252.0"), Some("270.0")),
                ("terms", Some("null"), Some("net 30")),
            ]
        );
        // Key order and spacing don't count as changes.
        assert_eq!(json_diff(r#"{"a":1,"b":2}"#, r#"{ "b": 2, "a": 1 }"#).unwrap(), []);
        // Not both JSON objects or arrays: compare as text instead.
        assert_eq!(json_diff("plain text", r#"{"a":1}"#), None);
        assert_eq!(json_diff("12", "13"), None);
        assert_eq!(json_diff(r#"["a"]"#, r#"["b"]"#).unwrap().len(), 1);
    }

    fn run(store: &mut Store, id: &str, minute: u32, title: &str, model: &str, steps: &[(&str, u32, &str)]) {
        let mut lines = vec![format!(
            r#"{{"v":1,"ts":"2026-12-16T21:{minute:02}:00Z","run":"{id}","kind":"run.start","run_type":"agent","solution":"inv","title":"{title}","attrs":{{"model":"{model}","pid":{minute},"host":"mac"}}}}"#
        )];
        for (name, ms, output) in steps {
            lines.push(format!(
                r#"{{"v":1,"ts":"2026-12-16T21:{minute:02}:30Z","run":"{id}","kind":"step","name":"{name}","step_type":"llm","duration_ms":{ms},"status":"ok","output":"{output}"}}"#
            ));
        }
        for line in lines {
            store.apply(parse_line(&line).unwrap());
        }
    }

    #[test]
    fn pairs_the_steps_of_two_runs() {
        let mut store = Store::default();
        run(&mut store, "old", 1, "inv-8.pdf", "qwen2.5", &[("load", 10, "ok"), ("first_read", 4000, "tax 252"), ("repair", 3000, "tax 252")]);
        run(&mut store, "new", 5, "inv-8.pdf", "qwen3.8", &[("load", 12, "ok"), ("guard", 5, "clean"), ("first_read", 2500, "tax 270")]);
        let (this, other) = (&store.runs["new"], &store.runs["old"]);

        let pairs = align_steps(&this.steps, &other.steps);
        let shape: Vec<(&str, bool, bool)> = pairs.iter().map(|p| (p.name(), p.this.is_some(), p.other.is_some())).collect();
        assert_eq!(
            shape,
            [("load", true, true), ("guard", true, false), ("first_read", true, true), ("repair", false, true)]
        );
        assert_eq!(pairs[0].same_output(), Some(true));
        assert_eq!(pairs[2].same_output(), Some(false));
        assert_eq!(pairs[1].same_output(), None);
        assert_eq!(pairs[2].extra_ms(), Some(-1500.0));
        assert_eq!(pairs[3].extra_ms(), None);

        // The model differs; host is the same and pid is ignored.
        assert_eq!(attr_changes(this, other), [("model".to_string(), Some("qwen3.8".to_string()), Some("qwen2.5".to_string()))]);
    }

    #[test]
    fn default_comparison_is_the_previous_run_of_the_same_input() {
        let mut store = Store::default();
        run(&mut store, "a", 1, "inv-8.pdf", "m", &[]);
        run(&mut store, "b", 2, "inv-9.pdf", "m", &[]);
        run(&mut store, "c", 3, "inv-8.pdf", "m", &[]);
        run(&mut store, "d", 4, "inv-8.pdf", "m", &[]);
        let pick = |id: &str| previous_run_of_same_input(store.runs.values(), &store.runs[id]).map(|r| r.id.as_str());
        assert_eq!(pick("d"), Some("c"));
        assert_eq!(pick("c"), Some("a"));
        assert_eq!(pick("a"), None); // nothing earlier
        assert_eq!(pick("b"), None); // no other run of that input
    }
}
