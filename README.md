# runboard

A desktop dashboard for AI agents and evals, written in Rust with
[egui](https://github.com/emilk/egui). It watches a folder of event files
and shows:

- **Live**: a run in progress or finished. Timeline of steps by type, step
  table with input and output, charts of any emitted metric, and the log.
- **Evals**: one result per test case, with pass rate, score, time and cost,
  compared against a baseline run so regressions stand out.

Runboard knows nothing about any particular solution. Anything that writes
the event format in [SPEC.md](SPEC.md) shows up in it.

![Agent State](/assets/agent.png)
![Evals](/assets/evals.png)

## Run

    cargo run -- sample-runs     # look at the bundled sample runs
    cargo run                    # watch ~/.runboard/runs (the default)
    cargo test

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

`schema/event.schema.json` is a JSON Schema for validating emitted events.

## Using the app

- The left panel lists runs, newest first. "Jump to new runs" selects each
  new run as it starts.
- **Live**: click a bar in the timeline or a row in the table to see that
  step's input and output. Charts and Log are tabs under the timeline.
- **Evals**: "Compare with" picks the baseline; it defaults to the previous
  eval run of the same solution and dataset. Click a column header to sort,
  click a row for the case detail. A case counts as regressed or improved
  when it flips between pass and fail, or its score moves by more than 0.05.
- "Open folder…" switches to another folder of run files. `RUNBOARD_DIR`
  changes the default folder for both the app and the emitters.

## Layout

| Path | What it is |
|---|---|
| `SPEC.md` | The event format. The contract between solutions and this app. |
| `schema/event.schema.json` | The same contract as a JSON Schema. |
| `src/event.rs` | Parses one line into a typed event. |
| `src/store.rs` | Builds runs from events; eval summary and comparison. |
| `src/watcher.rs` | Background thread that tails the folder. |
| `src/app.rs` | The egui UI. |
| `emitters/` | Emitter helpers and demos for Python and Node. |
| `examples/demo_agent.rs` | Rust emitter and live demo. |
| `examples/make_samples.py` | Regenerates `sample-runs/`. |
| `sample-runs/` | One agent run and two comparable eval runs. |

## Ideas to extend

- Nest child steps under their parent in the timeline (`parent` is in the spec)
- A filter by solution, and deleting or archiving old runs
- Diff view between output and baseline output
- A socket transport for remote agents
