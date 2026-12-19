# Changelog

## 2026-12-19

Runboard now answers "how is the project doing over time" as well as "what
happened in this run". The event format gained optional fields only, so it
is still version 1 and run files written before today load unchanged.

### Added

**Outcomes: how a run came out, in the solution's own terms**

- `run.end` accepts an optional `outcome` label (for example `COMPLETED`,
  `QUARANTINED`) and an `outcome_level` of `good`, `warn` or `bad`. Status
  still means "did the program run"; outcome means "what did it conclude".
  A pipeline that correctly quarantines a document used to show as a plain
  `ok`; it can now report `QUARANTINED` at level `warn`.
- The run list shows the outcome under each title. The dot is green, amber
  or red by level.
- "Only runs needing attention" checkbox in the run list. It keeps runs that
  ended in an error, were cancelled, were abandoned, or reported a warn or
  bad outcome. The filter box matches outcome text too.
- The outcome appears next to the status in the run header.

**Trends tab: all runs together, per hour or per day**

- Pick a solution and a window: 24 hours, 7 days, 30 days, or everything.
- Six readouts, each compared with the window just before: runs, share
  needing attention, error rate, median run time, the time 95% of runs
  finish within, and tokens per run.
- Four charts: runs by result (stacked by outcome), run time (median and
  95th percentile), tokens per run, and eval pass rate over time.
- "Model calls" table: for each model, the number of calls, errors, median
  time, tokens per second, time to first token and total tokens, over every
  model step in the window.
- "Latest eval for each dataset and model" table: pass rate, mean score,
  cases and number of runs.

**Abandoned runs**

- A run with no `run.end` whose program is gone is shown as "abandoned"
  (amber) instead of "running" forever. When the run recorded its host and
  process id and ran on this machine, Runboard checks whether the process
  still exists, every two seconds. Otherwise a run counts as abandoned after
  60 minutes without a new event.

**Event format (SPEC.md, schema/event.schema.json)**

- `run.end`: `outcome`, `outcome_level`.
- `step`: `model`, the model that did an `llm` step. Viewers fall back to
  the run's `model` attribute when a step doesn't give one.
- `run.start` attributes written by the bundled emitters: `host`, `pid`,
  `git_sha` (with `+changes` when tracked files are modified), `emitter`.
- Reader rule for abandoned runs.
- `tokens_per_sec` is now defined as generation speed: output tokens over
  the time spent generating, not counting the wait for the first token.

**Python emitter (`emitters/python/runboard.py`, now `python/2`)**

- Any function can report to the open run without being handed it:
  `runboard.step`, `runboard.log`, `runboard.metric`, `runboard.set_outcome`,
  `runboard.current_run`. Outside a run they do nothing.
- `runboard.step` works as a `with` block or as a decorator (`@runboard.step`,
  `@runboard.step("plan", "llm")`). `capture=True` also records arguments and
  the return value.
- Steps opened inside a step become its children automatically.
- `step.usage_from(response)` reads token counts from Ollama, OpenAI-style
  and Anthropic responses. `step.set_usage(...)` sets them by hand.
- `step.first_token()` records time to first token and generation speed for
  streamed replies.
- `model=` on steps.
- `run.set_outcome(label, level)`.
- A run still open when the program exits is ended as an error.
- Host, process id and git commit are recorded on every run.
- Safe to report into one run from several threads. `runboard.bind(fn)`
  carries the open run to a worker thread.
- `async with` and decorated `async def` functions are supported.
- `Run(..., enabled=False)` turns reporting off for that run.
- Existing calls (`run.step`, `run.log`, `run.eval_case`) work unchanged.

**Node emitter (`emitters/node/runboard.mjs`, now `node/2`)**

- `run.setOutcome(label, level)`, a `model` option on steps, the same
  automatic run attributes, and ending open runs when the process exits.
- Not added: the "current run" behavior. In Node you still pass `run` to
  the code that reports.

**Other**

- `examples/make_history.py` writes two weeks of made-up runs for trying the
  Trends tab: `python3 examples/make_history.py`, then
  `cargo run -- /tmp/runboard-history`.
- `src/trends.rs` (roll-ups across runs) and `src/host.rs` (host name and
  process checks). New dependency on Unix: `libc`.

### Changed

- `APP_INTEGRATION.md` is rewritten around the new Python emitter: wrap one
  execution in a `Run`, mark functions as steps, report the model and
  tokens, then optionally logs, an outcome and evals.
- `README.md` describes the Trends tab, outcomes and abandoned runs.
- The demo emitters set an example outcome.
- A new run arriving no longer switches away from the Trends tab. Clicking a
  run still opens it.

### Fixed

- Rows in the Steps and Evals tables only highlighted and took clicks while
  the pointer was between pieces of text. The whole row now responds.
- Run list entries were only clickable on the title text. Each entry is now
  one click target covering both lines and the full width, with a hover
  highlight.
- Side effect of both: text inside table rows and the run list can no longer
  be drag-selected. Text in the detail panels still can.

### Not done yet

- The Rust emitter in `examples/demo_agent.rs` has none of the new emitter
  behavior beyond an example outcome.
- No on-disk index. Trends are computed from the runs already held in
  memory, which is fine until the history is large enough to slow startup.
- Planned next: comparing two runs side by side, grouping failed eval cases
  by what failed, and a prompt lab.

### Testing

- `cargo test`: 30 tests pass, on Linux.
- The Python emitter was exercised by a script covering nesting, decorators,
  threads, async, exit handling and the three response formats; its output
  validates against `schema/event.schema.json`.
- The row-hover fix was reproduced and confirmed with a simulated pointer.
- Not yet run on macOS, and not yet used against a real model.

### Projects updated to the new emitter (outside this repository)

- `~/ai_prod/invoice_extracton_local_prototype`: reports the document
  status as the outcome and the model name on each model call.
- `~/ai_prod/quality_investigator`: reports the brief's verdict (or why the
  run stopped) as the outcome, `TARGETS_MET` or `TARGETS_MISSED` on eval
  runs, and the model name on each model call.
