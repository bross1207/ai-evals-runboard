# runboard

A desktop dashboard for AI agents and evals, written in Rust with
[egui](https://github.com/emilk/egui). It watches a folder of event files
and shows:

- **Live**: a run in progress or finished. Timeline of steps by type, step
  table with input and output, charts of any emitted metric, and the log.
- **Evals**: one result per test case, with pass rate, score, time and cost,
  compared against a baseline run so regressions stand out.
- **Trends**: all runs together, per hour or day. How many, how they came
  out, how long they took, tokens per run, and eval pass rate over time.

Runboard knows nothing about any particular solution. Anything that writes
the event format in [SPEC.md](SPEC.md) shows up in it.
![Runboard](/assets/runboard.png)
![Agent State](/assets/agent.png)
![Evals](/assets/evals.png)
![What Evals Failed](/assets/runboard-what-failed.png)
![Comparisons](/assets/runboard-compare.png)

## Run

    cargo run -- sample-runs     # look at the bundled sample runs
    cargo run                    # watch ~/.runboard/runs (the default)
    cargo test

To see the Trends tab with two weeks of made-up history:

    python3 examples/make_history.py
    cargo run -- /tmp/runboard-history

To watch a run arrive live, start `cargo run` in one terminal and in another:

    cargo run --example demo_agent           # Rust
    python3 emitters/python/demo.py          # Python
    node emitters/node/demo.mjs              # Node

The first build takes a few minutes.

## Add this to the Applications Folder

    bash scripts/bundle-macos.sh             # builds target/release/bundle/Runboard.app
    bash scripts/bundle-macos.sh --install   # also copies it into /Applications

The result is a normal macOS app with its own icon: open it from Launchpad
or Spotlight, keep it in the Dock, or drag it to the Desktop. Run the script
again after changing the code to rebuild it. The icon lives in `assets/`
(`icon.png` is the 1024-pixel master, `icon.icns` is what macOS uses).

An app opened from Finder does not see `RUNBOARD_DIR` from your shell; it
watches `~/.runboard/runs`, and "Open folder…" switches to another one.


## Adding it to a solution

Give [SPEC.md](SPEC.md) to whoever (or whatever) is writing the solution. It
defines the folder, the file naming, every event kind, and a checklist. The
short version: append one JSON object per line to
`~/.runboard/runs/<run id>.jsonl`.

Ready-made emitters, each a single file with no dependencies:

| Language | File | Demo |
|---|---|---|
| Python | `emitters/python/runboard.py` | `emitters/python/demo.py` |
| Node | `emitters/node/runboard.mjs` | `emitters/node/demo.mjs` |
| Rust | the `Run` struct in `examples/demo_agent.rs` | same file |

The Python emitter does the most for you: any function can report to the
open run without being handed it (`@runboard.step`, `runboard.log`), steps
nest by themselves, and `step.usage_from(response)` reads token counts from
Ollama, OpenAI-style and Anthropic responses. Python and Node both record
the host, process id and git commit, and end a run as an error if the
program exits with it still open. [APP_INTEGRATION.md](APP_INTEGRATION.md)
walks through adding it to a program.

`schema/event.schema.json` is a JSON Schema for validating emitted events.

## Using the app

- The left panel lists runs, newest first. "Jump to new runs" selects each
  new run as it starts. The dot is green, amber or red for how the run came
  out; a run can report its own outcome (`COMPLETED`, `QUARANTINED`), and an
  amber one ran fine but wants a person to look. "Only runs needing
  attention" hides the green ones, and the filter box matches outcomes too.
  A run whose program died without ending it shows as "abandoned".
- **Live**: click a bar in the timeline or a row in the table to see that
  step's input and output. Charts, Log and Compare are tabs under the
  timeline.
- **Compare** (in Live) puts the run next to another run of the same
  solution. An earlier run with the same title, such as the same document
  processed before, is picked for you. It shows the result, time, steps and
  tokens of both, which settings differed (model, git commit), and the two
  runs' steps lined up by name. Click a step to see how its output differs:
  field by field when both outputs are JSON, otherwise line by line.
- **Evals**: "Compare with" picks the baseline; it defaults to the previous
  eval run of the same solution and dataset. Click a column header to sort,
  click a row for the case detail. A case counts as regressed or improved
  when it flips between pass and fail, or its score moves by more than 0.05.
  "What failed" groups the failed cases by reason and by tag, with the count
  against the baseline; click a group to see only its cases. Reasons come
  from the `failures` a case reports (see SPEC.md), or its error.
- **Trends**: pick a solution and a window (24 hours to everything). The
  readouts compare the window with the one just before it. "Need attention"
  is the share of finished runs that ended amber or red. Runs are grouped by
  the hour or day they started, in local time. Eval runs are left out of the
  run counts and shown in their own chart and table, one row per dataset and
  model. "Model calls" lists every model step in the window by model: how
  many, errors, median time, and speed where the step reported it.
- "Open folder…" switches to another folder of run files. `RUNBOARD_DIR`
  changes the default folder for both the app and the emitters.

## Layout

| Path | What it is |
|---|---|
| `SPEC.md` | The event format. The contract between solutions and this app. |
| `schema/event.schema.json` | The same contract as a JSON Schema. |
| `src/event.rs` | Parses one line into a typed event. |
| `src/store.rs` | Builds runs from events; eval summary and comparison. |
| `src/trends.rs` | Roll-ups across runs for the Trends tab. |
| `src/diff.rs` | Comparing text, JSON fields and the steps of two runs. |
| `src/host.rs` | This machine's name and whether a process is alive, for spotting abandoned runs. |
| `src/watcher.rs` | Background thread that tails the folder. |
| `src/app.rs` | The egui UI. |
| `emitters/` | Emitter helpers and demos for Python and Node. |
| `examples/demo_agent.rs` | Rust emitter and live demo. |
| `examples/make_samples.py` | Regenerates `sample-runs/`. |
| `examples/make_history.py` | Writes two weeks of made-up runs for trying the Trends tab. |
| `sample-runs/` | One agent run and two comparable eval runs. |

## Ideas to extend

- Nest child steps under their parent in the timeline (`parent` is in the spec)
- A solution filter on the run list, and deleting or archiving old runs
- A prompt lab: re-run a recorded model step with a changed prompt or model
- A socket transport for remote agents
