# Changelog

## 2026-12-21: feedback on runs, eval sets from runs, and cost

### Added

- **Feedback.** A finished run can be rated Good or Bad, with a short
  reason and an optional note. The rating is appended to the run's own
  file as a new `feedback` event. The run list marks rated runs and has an
  "Only runs rated bad" filter. Trends shows how many rated runs were
  rated bad and a table of the reasons.
- **Add to eval set.** A run can be saved as a test case (input, expected
  answer, phrases the answer must include) in `datasets/<name>.jsonl`
  inside the runs folder, for the solution's own eval to read.
- **Cost.** `prices.json` in the runs folder holds dollars per million
  tokens per model name or prefix, edited with "Model prices…" on the
  Trends tab. Steps with tokens but no `cost_usd` are priced from it.
  Trends shows cost, cost per run and cost per good result, and a Cost
  column per model; Live shows cost per run and per step.
- Python emitter: `runboard.feedback(run_id, rating, reason=None,
  note=None)`, for an application whose own users rate answers.
- SPEC.md: section 3.9 (`feedback`), section 10 (eval sets), section 11
  (model prices). The JSON Schema covers `feedback`.

- README: sections and screenshots for feedback and cost. All the
  screenshots were taken again, so every one shows the current window
  (the "Only runs rated bad" filter, the feedback row, the version label).
- The Model prices window opens in the middle of the app, larger, with
  text three points bigger than elsewhere.
- `examples/make_history.py` also writes ratings on some runs and a
  `prices.json` with made-up prices, so Trends has feedback and cost to
  show. An existing `prices.json` is left alone.

- **Prompt-cache tokens in cost.** Three new well-known metrics,
  `cache_read_tokens`, `cache_write_tokens` and `cache_write_1h_tokens`,
  and three optional prices per model to go with them. Cached tokens are
  charged at their own prices instead of being left out. Where a cache
  price is missing they are charged at the input price and the figure is
  marked as an estimate (`≈`), on the step, the run and Trends.
- Python emitter (`python/3`): `usage_from` reads cache counts from
  Anthropic and OpenAI-style responses and records `input_tokens` as the
  part charged at the normal rate for both.
- Trends: "Input from cache", and a line naming how many model calls are
  missing from the cost or estimated.
- "How cost is worked out" in the Model prices window, and the same rules
  in full in the README's Cost section, with a table of every known way
  the figure can differ from a provider's bill.
- "Tokens in" and the tokens column now count everything sent, cached or
  not.

### Changed

- `input_tokens` is now defined as excluding cached tokens (SPEC section
  4). Nothing changes for runs without prompt caching. A program that
  used an OpenAI-style API with caching and the old emitter recorded
  cached tokens inside `input_tokens`; those old runs are priced as if
  nothing had been cached.

### Fixed

- Trends: when the readouts did not fit on one line, everything below
  them disappeared. They now continue on a second line.

### Notes

- Cost covers input, output and cache tokens only. Batch discounts,
  long-prompt, regional and speed surcharges and per-request fees are not
  applied; a program billed that way should report `cost_usd`.
- An OpenAI-style cache-write count is not read by `usage_from`, because
  how it relates to the prompt total could not be confirmed. Pass it with
  `set_usage` if your model charges for cache writes.
- The cache handling was checked with made-up usage blocks in the shapes
  the providers document, not against live Anthropic or OpenAI calls.
- No change to `v`: `feedback` is a new optional event kind, which older
  readers skip.
- A `feedback` line is not counted as activity: it does not make an
  abandoned run look alive or stretch a run's duration.
- Solutions with a vendored copy of the Python emitter only need the new
  copy if they want `runboard.feedback`.
- Runboard ships no prices; the list starts empty.
- Checked on Linux with simulated clicks: rating, the bad-only filter,
  adding to an eval set, and the cost figures. Typing into the reason,
  note and price fields could not be simulated and was not exercised;
  nothing was run on macOS.

## 2026-12-20: download for macOS

### Added

- README: a "Download" section and a link under the introduction, both
  pointing at the latest GitHub release, for the signed and notarized
  `Runboard-<version>.dmg` (Apple silicon, macOS 11 or newer).
- The version from `Cargo.toml` is shown in the top right corner of the
  window. Clicking it opens the releases page on GitHub.

- `scripts/bundle-macos.sh --release`: after building, signs the app with
  a Developer ID, packs it as `Runboard-<version>.dmg`, and has Apple
  notarize it, in one command. It can be combined with `--install`, and
  `--help` lists the options.

### Notes

- `--release` hands the signing to the separate
  `~/dev/app_signing/sign-app.sh` script (`SIGN_APP` points it elsewhere),
  so no certificate details live in this repository. Without that script
  and a Developer ID certificate, `--release` stops with a message before
  building; the plain build and `--install` work as before.
- Each new version has to be signed and notarized again and attached to a
  new release.
- `--release` was checked with stand-ins for Apple's tools, not on a Mac.
- The download link only works once a release with the `.dmg` attached is
  published.

## 2026-12-19, fourth update: building on Windows

### Added

- `scripts/build-windows.ps1`: builds Runboard on Windows and, with
  `-Install`, copies it to `%LOCALAPPDATA%\Programs\Runboard` and adds a
  Start Menu shortcut for the current user.
- `assets/icon.ico`, the icon for that shortcut.
- README: what you need to build on a Mac, and a "Build it on Windows"
  section.

### Changed

- The macOS bundle identifier is now `io.github.bross1207.runboard` (was
  `dev.local.runboard`), ahead of signed releases. Run files are not
  affected: they stay in `~/.runboard/runs`. Rebuild and reinstall with
  `bash scripts/bundle-macos.sh --install` to pick it up.

### Not verified

- Nothing here has been run on Windows: not the script, and not a Windows
  build of the app. The code already avoided Unix-only calls outside
  `src/host.rs`, which has a Windows fallback, but that is by reading, not
  by compiling.
- The `.exe` has no embedded icon; the shortcut and the window have one.

## 2026-12-19, third update: the Lab

Run a recorded model call again with a changed prompt or model, and see
what changes. The event format gains optional additions and stays at
version 1.

### Added

**Lab tab**

- "Open in Lab" on any model step (Live → Steps → click the step) loads
  its system prompt, messages, model and settings into an editor.
- Run sends the request to Ollama and streams the reply. Stop ends it.
  The result line gives the total time, time to first token, tokens per
  second as the server measured it, token counts and any model load time,
  and warns when the reply was cut off at the token limit.
- "Compare with original" shows the new reply against the recorded output:
  field by field for JSON, otherwise line by line.
- Every attempt is saved as a run under the solution `prompt-lab`, with the
  full request, the reply and the numbers. Attempts at the same step share
  a title, so Live → Compare pairs each attempt with the previous one.
- Model list from the server (`/api/tags`), local models first. Cloud
  models are marked and selecting one shows a warning, because the request
  then leaves the computer and may be charged.
- The server address comes from `OLLAMA_HOST` (default
  `http://localhost:11434`) and can be edited in the tab.
- A request can also be written from scratch.

**Event format (SPEC.md, schema/event.schema.json)**

- `step`: `request`, the whole request of a model call: its messages, model
  and settings, plus `images_omitted` and `truncated` when the record is
  not complete.
- New event kind `prompt`: a long text shared by many requests in a run,
  typically the system prompt, written once and referred to by id.

**Emitters**

- Python: `step.record_request(messages, model=None, **params)`. System
  prompts of 400 characters or more are written once per run. Images are
  replaced by a note. Up to 200,000 characters are kept, so the request can
  be replayed whole.
- Node: a step can set `step.request`; it is written as given.

### Limits

- Ollama only. The call to the model is one function (`lab::send`), so
  adding Claude, OpenAI or Copilot is a matter of adding a provider there;
  the tab itself would not change.
- Text only. Images in the original call are not recorded or replayed.
- One step at a time. Tool calls are not replayed: a step that asked for
  tools is loaded as its text messages only.
- A step that did not record its request is loaded from its input alone,
  with a note to add the system prompt by hand.

### Testing

- `cargo test`: 47 tests pass, on Linux. They include sending a request to
  a stand-in server, streaming, stopping, server errors, a dropped
  connection, and reading back a saved attempt.
- The tab was driven end to end with simulated clicks against a mock of
  Ollama's API: open a step, run, stop, run to completion, compare.
- Not yet run against a real Ollama, and not on macOS. The streamed line
  formats in the tests are ones captured from Ollama 0.40.23. One thing to
  watch on first use: "Skip thinking" sends `think: false`, which I have not
  confirmed every model accepts; untick it if the server rejects a request.

## 2026-12-19, second update: comparing runs and grouping failures

Two views for finding out why something went wrong. Both use optional
additions to the event format, which stays at version 1.

### Added

**Compare: this run next to another (Live tab)**

- A "Compare" section beside Steps, Charts and Log. It lists the other
  runs of the same solution, earlier runs with the same title first, and
  picks the most recent earlier run with the same title by itself. For a
  document pipeline that is the same document processed before.
- A summary of both runs: result, time, steps, errors and tokens, with the
  change, and which run attributes differed (model, git commit and so on).
- The two runs' steps lined up by name, with each side's time and tokens
  and whether the outputs match. A step only one run has (a repair call,
  say) gets its own row.
- Click a step to compare its output or its input. Two JSON outputs are
  compared field by field (`tax_amount: 65.0 → 83.0`), ignoring key order
  and spacing. Anything else is compared line by line.

**"What failed" (Evals tab)**

- Failed cases grouped by reason and by tag, each with its count and the
  change against the baseline run. Clicking a reason or a tag narrows the
  case table to those cases.
- The reason is each name in the case's new `failures` list. A failed case
  without one is grouped by the first line of its error.
- The case detail lists what the case failed on, and, when the case and its
  baseline both have JSON output, which fields changed since the baseline.

**Event format (SPEC.md, schema/event.schema.json)**

- `eval.case`: `failures`, a list of short names of what was wrong (at most
  30, each at most 80 characters).

**Emitters**

- Python: `run.eval_case(..., failures=[...])`.
- Node: `run.evalCase(id, { ..., failures: [...] })`.

**Other**

- `src/diff.rs`: line, JSON-field and step comparison.
- `examples/make_history.py` now includes three documents processed twice
  (to try Compare) and eval cases with failure names and tags.
- `sample-runs/` regenerated: failed cases carry `failures`.

### Fixed

- A table could draw over the detail panel docked below it when little
  height was left (the Steps and Evals tables, and the new comparison
  table). Tables now shrink and scroll instead.

### Testing

- `cargo test`: 37 tests pass, on Linux.
- Compare and "What failed" were driven with simulated clicks in a virtual
  display: opening Compare, opening a step's field and line comparison, and
  narrowing the case table by reason.
- Not yet run on macOS.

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
