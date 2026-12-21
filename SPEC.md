# Runboard event format, version 1

This document defines how a program reports what it is doing so that
Runboard (or any other tool) can display it. It is written to be handed to a
developer or a coding agent with the instruction: "make this solution emit
Runboard events."

The format covers two uses:

- **Live runs**: an agent or pipeline reporting its steps, metrics and logs
  as they happen.
- **Eval runs**: a test harness reporting one result per test case.

It has no dependency on Runboard itself. An emitter is about 30 lines in any
language; reference emitters for Python and Node are in `emitters/`.

The key words MUST, SHOULD and MAY are used as in RFC 2119.

## 1. Transport

Events are written to **JSON Lines files in a shared folder**.

- The default folder is `~/.runboard/runs/`. If the environment variable
  `RUNBOARD_DIR` is set, emitters MUST write there instead.
- Each run writes to its own file, named `<run id>.jsonl`.
- A file is UTF-8 text. Each line is one complete JSON object followed by
  `\n`. A JSON object MUST NOT span lines.
- Files are append-only. An emitter MUST NOT rewrite or truncate a file it
  has started.
- An emitter SHOULD write each event as soon as it happens and flush it, so
  that a viewer sees live progress. Write the whole line in a single write
  call.
- An emitter MUST create the folder if it does not exist.

There is no server, socket or network call. If the folder is unwritable the
emitter SHOULD disable itself quietly; reporting must never break the
program being observed.

## 2. Event envelope

Every event is a JSON object with these fields:

| Field | Type | Required | Meaning |
|---|---|---|---|
| `v` | integer | yes | Format version. Always `1` for this document. |
| `ts` | string | yes | When the event happened: RFC 3339 timestamp in UTC with millisecond precision, e.g. `2026-12-16T21:54:03.120Z`. |
| `run` | string | yes | Run id. The same for every event of a run and equal to the file name without `.jsonl`. Use only letters, digits, `.`, `_` and `-`; at most 100 characters. |
| `kind` | string | yes | Event kind, from section 3. |
| `metrics` | object | no | Numeric measurements: string keys, number values. See section 4. |
| `attrs` | object | no | Free-form descriptive data. Values SHOULD be strings, numbers or booleans. |

A good run id is a UTC timestamp plus a short random suffix, e.g.
`20261216-215403-k3f9`. That makes files sort by start time and avoids
collisions.

Other fields depend on the kind. Events in a file MUST be in the order they
happened.

## 3. Event kinds

### 3.1 `run.start`

The first event of a run. Exactly one per run.

| Field | Type | Required | Meaning |
|---|---|---|---|
| `run_type` | string | yes | `"agent"` for live runs, `"eval"` for eval runs. |
| `solution` | string | yes | Name of the program or project emitting, e.g. `"invoice-agent"`. Viewers group and filter by it. |
| `title` | string | no | Human-readable label for this run, e.g. the task or the eval suite name. |
| `attrs` | object | no | Recommended keys: `model`, `dataset` (eval runs), and the environment keys below. |

```json
{"v":1,"ts":"2026-12-16T21:54:03.120Z","run":"20261216-215403-k3f9","kind":"run.start","run_type":"agent","solution":"invoice-agent","title":"Process March invoices","attrs":{"model":"qwen3-coder"}}
```

Environment keys. The bundled emitters add these themselves:

| Key | Meaning |
|---|---|
| `host` | Name of the machine the program ran on. |
| `pid` | Process id of the program. With `host`, lets a viewer on the same machine tell that the program has died (section 6). |
| `git_sha` | Short commit the code was at, with `+changes` appended if tracked files were modified. |
| `emitter` | Which emitter wrote the file, e.g. `"python/2"`. |

### 3.2 `run.end`

The last event of a run. A run with no `run.end` is treated as still
running.

| Field | Type | Required | Meaning |
|---|---|---|---|
| `status` | string | yes | `"ok"`, `"error"` or `"cancelled"`. |
| `error` | string | no | Short message when `status` is `"error"`. |
| `outcome` | string | no | How the run came out, in the solution's own words: `"COMPLETED"`, `"QUARANTINED"`, `"sent to review"`. One short line, at most 40 characters. |
| `outcome_level` | string | no | `"good"`, `"warn"` or `"bad"`: how that outcome should be read. |
| `metrics` | object | no | Run totals, if the emitter wants to state them. |

```json
{"v":1,"ts":"2026-12-16T21:55:10.002Z","run":"20261216-215403-k3f9","kind":"run.end","status":"ok"}
```

`status` says whether the program ran; `outcome` says what it concluded. A
pipeline that correctly quarantines a suspicious document ran fine
(`"status":"ok"`) but the result still needs a person
(`"outcome":"QUARANTINED","outcome_level":"warn"`):

```json
{"v":1,"ts":"2026-12-16T21:55:10.002Z","run":"20261216-215403-k3f9","kind":"run.end","status":"ok","outcome":"QUARANTINED","outcome_level":"warn"}
```

- Use a small fixed set of outcome labels per solution. Viewers count and
  chart runs by label, so `"NEEDS_REVIEW"` is useful and
  `"3 errors in invoice 1042"` is not; details belong in `log` events.
- Viewers flag `warn` and `bad` runs for attention. Without
  `outcome_level`, the outcome is only a label and the level follows
  `status`. A run with `"status":"error"` is always treated as bad.

### 3.3 `step`

One finished unit of work: a model call, a tool call, a retrieval. Emit it
when the work completes.

| Field | Type | Required | Meaning |
|---|---|---|---|
| `name` | string | yes | What was done, e.g. `"plan"`, `"read_file"`, `"search_invoices"`. |
| `step_type` | string | yes | `"llm"`, `"tool"`, `"retrieval"` or `"other"`. |
| `duration_ms` | number | yes | How long it took. `ts` is the time it **finished**. |
| `status` | string | yes | `"ok"` or `"error"`. |
| `error` | string | no | Short message when `status` is `"error"`. |
| `span` | string | no | Id of this step, unique within the run. Needed only if it has a matching `step.start` or child steps. |
| `parent` | string | no | `span` of the step this one ran inside. |
| `model` | string | no | The model that did the work, for `llm` steps. Needed when a run uses more than one model; otherwise viewers fall back to `attrs.model` of the run. |
| `input` | string | no | What went in (prompt, tool arguments). See section 5. |
| `output` | string | no | What came out (completion, tool result). See section 5. |
| `request` | object | no | For `llm` steps: the whole request, so the call can be replayed. See below. |
| `metrics` | object | no | For `llm` steps, use `input_tokens`, `output_tokens` and `cost_usd` when known, and `ttft_ms` and `tokens_per_sec` when measured. |

```json
{"v":1,"ts":"2026-12-16T21:54:05.870Z","run":"20261216-215403-k3f9","kind":"step","name":"plan","step_type":"llm","duration_ms":2710,"status":"ok","input":"You are an invoice agent...","output":"1. List the files...","metrics":{"input_tokens":812,"output_tokens":164,"cost_usd":0.0031}}
```

**`request`.** `input` is for reading: usually the last message, cut to
16,000 characters. `request` is for replaying: everything that was sent.

| Field | Type | Required | Meaning |
|---|---|---|---|
| `messages` | array | yes | The chat messages in order. Each has a `role` (`system`, `user`, `assistant`, ...) and either `content` (a string) or `prompt` (the `id` of a `prompt` event earlier in the run, section 3.8). |
| `model` | string | no | The model the request named. |
| `params` | object | no | Settings sent with it: `temperature`, `max_tokens` and so on. |
| `images_omitted` | integer | no | How many images the request carried that were not recorded. |
| `truncated` | boolean | no | `true` if the messages were cut, so a replay would not be faithful. |

```json
{"v":1,"ts":"2026-12-16T21:54:05.870Z","run":"20261216-215403-k3f9","kind":"step","name":"plan","step_type":"llm","model":"qwen3.8:27b","duration_ms":2710,"status":"ok","request":{"model":"qwen3.8:27b","messages":[{"role":"system","prompt":"p1"},{"role":"user","content":"Process the March invoices."}],"params":{"temperature":0}}}
```

Emitters SHOULD keep a request whole (the bundled ones allow 200,000
characters) and MUST NOT record images or secrets in it.

### 3.4 `step.start` (optional)

Announces that a step has begun, so a viewer can show it as in progress.
Useful for slow steps. If used, the later `step` event MUST carry the same
`span`.

| Field | Type | Required | Meaning |
|---|---|---|---|
| `span` | string | yes | Id of the step, unique within the run. |
| `name` | string | yes | As in `step`. |
| `step_type` | string | yes | As in `step`. |
| `parent` | string | no | As in `step`. |

```json
{"v":1,"ts":"2026-12-16T21:54:03.160Z","run":"20261216-215403-k3f9","kind":"step.start","span":"s1","name":"plan","step_type":"llm"}
```

### 3.5 `metric`

A sample of one or more numbers at a point in time, for charting things that
are not tied to a step: queue depth, memory, tokens per second, a running
score.

| Field | Type | Required | Meaning |
|---|---|---|---|
| `metrics` | object | yes | One or more named numbers. Each name becomes a chart series. |

```json
{"v":1,"ts":"2026-12-16T21:54:06.000Z","run":"20261216-215403-k3f9","kind":"metric","metrics":{"queue_depth":14,"tokens_per_sec":38.2}}
```

### 3.6 `log`

A line of text for the run's log.

| Field | Type | Required | Meaning |
|---|---|---|---|
| `level` | string | yes | `"debug"`, `"info"`, `"warn"` or `"error"`. |
| `message` | string | yes | The text. |

```json
{"v":1,"ts":"2026-12-16T21:54:06.310Z","run":"20261216-215403-k3f9","kind":"log","level":"warn","message":"Invoice 1042 has no due date; using net 30"}
```

### 3.7 `eval.case`

The result of one test case in an eval run.

| Field | Type | Required | Meaning |
|---|---|---|---|
| `case` | string | yes | Stable id of the test case. Two runs are compared by matching this id, so it MUST stay the same across runs of the same dataset. |
| `passed` | boolean | yes | Whether the case met its pass criterion. |
| `score` | number | no | Quality from `0.0` (worst) to `1.0` (best). If omitted, viewers use `1` for passed and `0` for failed. |
| `input` | string | no | The test input or prompt. See section 5. |
| `expected` | string | no | The reference answer, if there is one. |
| `output` | string | no | What the system produced. |
| `error` | string | no | Set if the case could not be run at all. |
| `tags` | array of strings | no | Categories for filtering, e.g. `["math","multi-step"]`. |
| `failures` | array of strings | no | For a failed case: short names of what was wrong, e.g. `["payment_terms","subtotal"]` or `["verdict is signal"]`. At most 30, each at most 80 characters. |
| `metrics` | object | no | Recommended: `duration_ms`, `input_tokens`, `output_tokens`, `cost_usd`. |

```json
{"v":1,"ts":"2026-12-16T22:10:41.500Z","run":"20261216-221030-p7qd","kind":"eval.case","case":"refund-policy-03","passed":true,"score":0.9,"input":"Can I return an opened item?","expected":"Yes, within 30 days...","output":"You can return it within 30 days...","tags":["policy"],"metrics":{"duration_ms":1840,"output_tokens":96}}
```

An eval run SHOULD set `attrs.dataset` and `attrs.model` in its `run.start`
so viewers can tell which runs are comparable.

Viewers group failed cases by the entries in `failures`, to show what an
eval mostly fails on. Use names that repeat across cases (the field that
was wrong, the check that failed), not sentences about one case; the
details belong in `output`. A failed case with no `failures` is grouped by
the first line of its `error`, if it has one.

```json
{"v":1,"ts":"2026-12-16T22:10:44.100Z","run":"20261216-221030-p7qd","kind":"eval.case","case":"inv-007-phone-photo","passed":false,"score":0.81,"tags":["vision"],"failures":["payment_terms","subtotal"]}
```

### 3.8 `prompt` (optional)

A long text that many requests in the run share, written once: typically
the system prompt. Requests refer to it by `id` (section 3.3). It MUST
appear in the file before the first step that refers to it.

| Field | Type | Required | Meaning |
|---|---|---|---|
| `id` | string | yes | Unique within the run, e.g. `"p1"`. |
| `text` | string | yes | The full text. Not subject to the 16,000-character cut. |

```json
{"v":1,"ts":"2026-12-16T21:54:03.150Z","run":"20261216-215403-k3f9","kind":"prompt","id":"p1","text":"You are an invoice agent. Return only JSON..."}
```

### 3.9 `feedback` (optional)

A person's verdict on a run. Unlike every other kind it is written after
the run has ended, and usually not by the program that produced the run:
Runboard appends one when you rate a run, and an application can append
one when its own user clicks a thumbs-up or thumbs-down. It goes in the
run's own file, so the verdict travels with the run.

| Field | Type | Required | Meaning |
|---|---|---|---|
| `rating` | string | no | `"good"`, `"bad"`, or `"none"` to withdraw an earlier rating. |
| `reason` | string | no | A short name for what was wrong or right, e.g. `"wrong value"`. At most 80 characters, one line. Viewers group runs by it, so reuse the same words. |
| `note` | string | no | Anything longer. |
| `dataset` | string | no | With `case`: the run was added to this eval set (section 10). |
| `case` | string | no | The id the run got in that eval set. |

A run may have several `feedback` lines; the last one with a `rating`
wins. A line with `dataset` and `case` and no `rating` only records that
the run was added to an eval set and leaves the rating as it was.

A `feedback` line's `ts` is when the verdict was given. Readers MUST NOT
use it as evidence that the run is still going, or count it towards the
run's duration.

```json
{"v":1,"ts":"2026-12-21T09:12:40.000Z","run":"20261216-215403-k3f9","kind":"feedback","rating":"bad","reason":"wrong value","note":"Quoted the withdrawn bulletin."}
{"v":1,"ts":"2026-12-21T09:13:05.000Z","run":"20261216-215403-k3f9","kind":"feedback","dataset":"invoice-agent-feedback","case":"20261216-215403-k3f9"}
```

## 4. Well-known metric names

Any metric name is allowed. Viewers give these names special treatment
(totals, units, formatting), so use them when they apply:

| Name | Unit | Meaning |
|---|---|---|
| `input_tokens` | tokens | Tokens sent to a model and charged at its normal input rate. Tokens read from or written to a prompt cache are NOT included; they have their own names below. |
| `cache_read_tokens` | tokens | Tokens sent that the provider read from its prompt cache. |
| `cache_write_tokens` | tokens | Tokens sent that the provider stored in its prompt cache, whatever their lifetime. |
| `cache_write_1h_tokens` | tokens | The part of `cache_write_tokens` stored with a one-hour lifetime. Never more than `cache_write_tokens`. |
| `output_tokens` | tokens | Tokens generated by a model, reasoning included. |
| `cost_usd` | US dollars | Cost of the call or case. |
| `duration_ms` | milliseconds | Elapsed time (in `eval.case`; `step` has its own field). |
| `ttft_ms` | milliseconds | Time to first token. |
| `tokens_per_sec` | tokens/second | Generation speed: output tokens over the time spent generating, not counting the wait for the first token. |

Everything sent to a model is `input_tokens + cache_read_tokens +
cache_write_tokens`; each token is in exactly one of the three. Providers
differ here, so an emitter has to even them out: Anthropic reports the
three separately already, while OpenAI-style APIs count cached tokens
inside `prompt_tokens`, from which they must be subtracted. Without prompt
caching, `input_tokens` is simply everything sent.

Metric names SHOULD be `snake_case` and include the unit when it is not
obvious (`queue_wait_ms`, `memory_mb`).

## 5. Text fields

`input`, `output` and `expected` SHOULD be strings. If the natural value is
structured (tool arguments, a message list), the emitter MAY supply any JSON
value instead; viewers display it as compact JSON.

Emitters SHOULD cut each text field to 16,000 characters and end a cut field
with `…[truncated]`. Long values slow every reader and are rarely read to the
end.

**Do not write secrets.** Event files are plain text on disk, readable by
any tool. Emitters MUST NOT include API keys, passwords or tokens, and
SHOULD redact personal data that is not needed for debugging.

## 6. Rules for readers

A reader (Runboard or anything else) MUST:

- Ignore fields it does not recognize.
- Ignore events whose `kind` it does not recognize.
- Skip a line that is not valid JSON or lacks a required envelope field, and
  keep reading the rest of the file.
- Not treat an incomplete final line (no trailing `\n`) as an error; the
  writer may be mid-write. Read it once the newline arrives.
- Accept a run whose file has no `run.start` (show it with defaults) or no
  `run.end` (show it as running).
- A run with no `run.end` whose program is gone SHOULD be shown as
  abandoned, not running. A viewer on the machine named in `attrs.host`
  can check whether process `attrs.pid` still exists. Otherwise, treat the
  run as abandoned after a long silence (Runboard uses 60 minutes; one slow
  model call can be silent for several).

## 7. Versioning

- `v` is `1` for everything in this document.
- Adding optional fields, metric names, `attrs` keys or event kinds does not
  change `v`; section 6 makes those additions safe.
- `v` increases only for a change an existing reader would misinterpret.
  Readers SHOULD skip events with a `v` higher than they support.

## 8. Minimal emitter

(Sections 10 and 11, at the end, describe two files Runboard itself
writes next to the runs: eval sets and model prices.)

The whole interface in Python, with no dependencies. `emitters/python/runboard.py`
is the same idea with step timing and eval helpers added.

```python
import json, os, secrets
from datetime import datetime, timezone
from pathlib import Path

class Run:
    def __init__(self, solution, run_type="agent", title=None, **attrs):
        now = datetime.now(timezone.utc)
        self.id = now.strftime("%Y%m%d-%H%M%S-") + secrets.token_hex(2)
        folder = Path(os.environ.get("RUNBOARD_DIR", Path.home() / ".runboard" / "runs"))
        try:
            folder.mkdir(parents=True, exist_ok=True)
            self._file = open(folder / f"{self.id}.jsonl", "a", encoding="utf-8")
        except OSError:
            self._file = None  # never break the program being observed
        self.emit("run.start", run_type=run_type, solution=solution, title=title, attrs=attrs)

    def emit(self, kind, **fields):
        if self._file is None:
            return
        now = datetime.now(timezone.utc)
        event = {"v": 1, "ts": now.isoformat(timespec="milliseconds").replace("+00:00", "Z"),
                 "run": self.id, "kind": kind}
        event.update({k: v for k, v in fields.items() if v is not None})
        self._file.write(json.dumps(event, ensure_ascii=False) + "\n")
        self._file.flush()

run = Run("my-agent", title="Demo")
run.emit("step", name="plan", step_type="llm", duration_ms=2710, status="ok",
         metrics={"input_tokens": 812, "output_tokens": 164})
run.emit("run.end", status="ok")
```

## 9. Checklist for adding this to a solution

1. Create one run per top-level task or eval suite, and emit `run.start`
   with a stable `solution` name.
2. Wrap each model call and tool call so it emits a `step` with its
   duration, status and token counts.
3. Emit `log` events for warnings and errors you would want to see later.
4. Emit `metric` events for anything worth charting over time.
5. For evals, emit one `eval.case` per test case with a stable `case` id,
   and set `attrs.dataset` and `attrs.model` on the run.
6. Emit `run.end` in a `finally` block so failures are recorded too, and
   when the process exits with a run still open. If the
   solution has its own result states, put them in `outcome` with an
   `outcome_level`.
7. Validate a sample file against `schema/event.schema.json`.

## 10. Eval sets collected from runs

"Add to eval set" in Runboard appends one line to
`datasets/<name>.jsonl` inside the runs folder. This file is not a run
and is not in the event format above. It is the hand-off from the people
reviewing runs to the solution's own eval: Runboard collects the cases,
the solution decides how to score them.

| Field | Type | Meaning |
|---|---|---|
| `id` | string | The case id: the id of the run it came from. |
| `added` | string | When it was added (UTC). |
| `solution` | string | The run's solution. |
| `source_run` | string | The run it came from. |
| `input` | string | What the run was asked. |
| `expected` | string | What a right answer is, in words. May be absent. |
| `must_include` | array of strings | Phrases a right answer has to contain. May be empty. |
| `output` | string | What the run actually answered, for reference. |
| `rating`, `reason`, `note` | string | The verdict on the run when it was added, if it had one. |
| `attrs` | object | The run's attributes (user, mode, model...), to reproduce it. |

At least one of `expected` and `must_include` is present. The same run
can be added more than once; a reader SHOULD let the last line for an
`id` win.

```json
{"id":"20261216-215403-k3f9","added":"2026-12-21T09:13:05.000Z","solution":"docs-retrieval","source_run":"20261216-215403-k3f9","input":"What torque for the yaw brake caliper bolts?","expected":"450 N·m, from SB-2025-03","must_include":["450"],"output":"465 N·m [1]","rating":"bad","reason":"wrong value","attrs":{"user":"tech"}}
```

## 11. Model prices

`prices.json` inside the runs folder maps a model name, or the start of
one, to dollars per million tokens. Runboard uses it to work out the cost
of `llm` steps that have token counts but no `cost_usd`. A step's own
`cost_usd` always wins.

```json
{
  "claude-sonnet": { "input": 3.0, "output": 15.0, "cache_read": 0.3, "cache_write": 3.75, "cache_write_1h": 6.0 },
  "gpt-5-mini": { "input": 0.25, "output": 2.0 }
}
```

The numbers above are placeholders, not current prices. A model is
matched to the longest name it starts with, ignoring case. Models with no
entry have no cost. `cache_read`, `cache_write` and `cache_write_1h` are
optional.

The cost of a step, in dollars:

```
( input_tokens × input
+ output_tokens × output
+ cache_read_tokens × cache_read
+ (cache_write_tokens − cache_write_1h_tokens) × cache_write
+ cache_write_1h_tokens × cache_write_1h ) ÷ 1,000,000
```

A cache price that is absent falls back, `cache_write_1h` to `cache_write`
and any of the three to `input`, and a viewer SHOULD mark a cost that
needed a fallback as an estimate. Nothing else enters the calculation: a
call billed with a discount, a surcharge or a per-request fee should
report `cost_usd`. The README's Cost section lists every known way the
result can differ from a provider's bill.
