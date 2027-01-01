# runboard

A desktop dashboard for AI agents and evals, written in Rust with
[egui](https://github.com/emilk/egui). It watches a folder of event files
and shows what your AI programs did, how well, and how that is changing.

| | |
|---|---|
| [Live](#live-one-run-step-by-step) | One run, step by step, as it happens |
| [Feedback](#feedback-rate-a-run-and-keep-the-bad-ones-as-test-cases) | Rate a run, and save it as a test case for your eval |
| [Cost](#cost-what-the-runs-cost) | What runs cost, from token counts and a price list |
| [Compare](#compare-two-runs-side-by-side) | Two runs of the same input, side by side |
| [Evals](#evals-results-per-test-case) | Results per test case against a baseline, and what failed |
| [Trends](#trends-all-runs-over-time) | All runs over time, per hour or day |
| [Lab](#lab-run-a-model-call-again-with-changes) | Run a recorded model call again with a changed prompt or model |

Runboard knows nothing about any particular solution. Anything that writes
the event format in [SPEC.md](SPEC.md) shows up in it. There is no server:
your program appends lines to a file and Runboard reads them.

**[Download for macOS](https://github.com/bross1207/ai-evals-runboard/releases/latest)**
(Apple silicon) · [build from source](#run) · [build on Windows](#build-it-on-windows)

![The Live tab: a run's timeline of steps, with the step table below](assets/agent.png)

## What it shows

### Live: one run, step by step

A run in progress or finished: a timeline of its steps by type (model
calls, tools, retrieval), a table of the steps with time and tokens, charts
of any metric the run emitted, and its log.

- Click a bar in the timeline or a row in the table to see that step's
  input and output.
- Charts, Log and Compare are tabs under the timeline.
- A step still running shows as in progress, with its elapsed time.
- Cost is shown per run and per model step, once it is known (see
  [Cost](#cost-what-the-runs-cost)).

### Feedback: rate a run, and keep the bad ones as test cases

![Feedback: a run rated Bad with a reason and a note, and the form that adds it to an eval set](assets/feedback.png)

Once a run has ended, a row above its timeline takes your verdict.

- **Good** or **Bad** rates the run. With Bad, give a short reason
  ("wrong value", "missed the newer bulletin"); "Used before" offers the
  reasons already in use, so the same problem keeps the same name. A longer
  note is optional. **Clear** withdraws the rating.
- The run list marks rated runs, and "Only runs rated bad" shows just those.
- **Add to eval set…** turns the run into a test case: what it was asked,
  what a right answer is, and any phrases a right answer must contain. The
  case is appended to `datasets/<name>.jsonl` in the runs folder. Runboard
  collects the cases; your solution's own eval reads that file and decides
  how to score them (format in [SPEC.md](SPEC.md), section 10).
- Trends shows how many rated runs were rated bad, and a table of the
  reasons, most common first.

The rating is one more line in the run's own file, so it travels with the
run. An application can write the same line when its own user clicks a
thumbs-down: `runboard.feedback(run_id, "bad", reason="wrong value")` in
the Python emitter.

### Cost: what the runs cost

![The Model prices window: prices per million tokens for each model, with the explanation of how cost is worked out opened](assets/model-prices.png)

Runboard shows a dollar figure per step, per run and across runs. Every
figure comes from the rules in this section and nothing else, so you can
check any of them by hand. The same rules are in the app, under **How cost
is worked out** in the Model prices window.

**Where a step's cost comes from**

1. If the step reports `cost_usd`, that number is used as is. The price
   list is not consulted.
2. Otherwise, if it is a model step with token counts, its model is looked
   up in the price list: the row with exactly that name, or else the
   longest row name the model's name starts with (so one `claude-sonnet`
   row covers every Sonnet version). Case is ignored. The model is the
   step's own `model`, or the run's `model` attribute if the step has none.
3. With a row found, the cost is:

   ```
   cost = ( input_tokens          × Input
          + output_tokens         × Output
          + cache_read_tokens     × Cache read
          + 5-minute cache writes × Cache write
          + cache_write_1h_tokens × Cache write, 1 h ) ÷ 1,000,000

   5-minute cache writes = cache_write_tokens − cache_write_1h_tokens
   ```

4. With no row, the step has no cost. It is counted as "no price", shown
   that way, and left out of every total, which says how many calls were
   left out.

**What the token counts mean**

| Count | Meaning |
|---|---|
| `input_tokens` | Tokens sent and charged at the normal input rate. Tokens read from or written to a prompt cache are not in this number. |
| `output_tokens` | Tokens the model wrote, reasoning included. |
| `cache_read_tokens` | Tokens sent that the provider read from its prompt cache. |
| `cache_write_tokens` | Tokens sent that the provider stored in its prompt cache. |
| `cache_write_1h_tokens` | The part of `cache_write_tokens` stored with a one-hour lifetime. |

Each token is in exactly one of the three input counts, so nothing is
charged twice. "Tokens in" on screen is all three added up: everything
that was sent.

Providers count differently, and the Python emitter's `usage_from` evens
that out. Anthropic already reports the three input counts separately.
OpenAI-style responses include cached tokens in the prompt total, so
`usage_from` takes them off it. If you record counts yourself, follow the
table.

**When a cache price is missing**

A row needs Input and Output. The three cache prices are optional. If a
step used cached tokens and its row has no price for them, they are charged
at a fallback price: one-hour writes at the Cache write price, and
otherwise at the Input price. The figure is then an estimate, usually too
high, and is marked: `≈` in front of it, "about" on the step, and a line on
Trends saying how many calls are affected. Fill in the cache prices and the
mark goes away.

**Totals**

- A run's cost is the sum of its steps' costs, plus any `cost_usd` its eval
  cases reported.
- Trends adds up the runs in the window. **Cost per run** divides by the
  number of runs. **Cost per good result** divides everything spent,
  failed runs included, by the runs that ended well: the number to quote
  when someone asks what an answer costs.
- **Input from cache** is `cache_read_tokens` as a share of everything
  sent.

**Where the figure can differ from your bill**

Runboard's cost is a calculation from token counts and the prices you
entered. It is not read from a provider's invoice. These are the known
ways it can be off:

| Limit | Effect | What to do |
|---|---|---|
| Batch discounts are not applied. | Too high for batch calls. | Report `cost_usd` from your program. |
| Higher prices for long prompts are not applied. | Too low above the provider's threshold. | Report `cost_usd`. |
| Surcharges for a region or a faster service tier are not applied. | Too low. | Enter the surcharged prices in the row, or report `cost_usd`. |
| Per-request fees (web search and other provider-run tools) are not counted. | Too low. | Report `cost_usd`. |
| A cache price is not set for a model that used caching. | Marked `≈`; usually too high, since cache reads are charged as input. | Fill in the cache prices. |
| A model has no row. | Its calls are left out, and the screen says how many. | Add the row. |
| OpenAI-style cache writes are not read by `usage_from`. Cache reads are. | Too low, only if your model charges extra for cache writes. | Pass `cache_write_tokens` with `set_usage`. |
| Runs recorded before prompt-cache support (emitter `python/2` or older) through an OpenAI-style API with caching on have cached tokens inside `input_tokens`. | Too high for those old runs. | Nothing to fix in the files; read those figures as upper bounds. |
| Prices are entered by hand and applied to every run when shown. | Wrong if a price is stale; old runs are re-priced at today's list, not the price in force when they ran. | Update the list when the provider changes prices. |
| Token counts are whatever the program recorded. | A step with no token counts has no cost. | Record usage on every model step (`usage_from`). |

Anything else is the formula above and nothing more. The cache handling
was checked with usage blocks in the shapes Anthropic and OpenAI document,
not against live calls, so compare a few runs with your provider's usage
page before relying on the totals.

**The price list**

- **Model prices…** on the Trends tab edits it. Prices are dollars per
  million tokens. Every model seen in your runs is listed, ready for its
  prices.
- It is saved as `prices.json` in the runs folder, so each runs folder has
  its own.
- Runboard ships no prices and never fetches any. Enter the ones on your
  provider's price page, and update them when they change.
- Costs are worked out when shown, not stored. Changing a price changes the
  figures for old runs too.
- Local models cost nothing per call and can stay unpriced. Giving one a
  hosted model's prices shows what the same work would cost there.

### Compare: two runs side by side

![Compare: two runs of the same document, with the fields that changed in one step](assets/runboard-compare.png)

Puts a run next to another run of the same solution, to answer "what did
it do differently this time".

- An earlier run with the same title, such as the same document processed
  before, is picked for you. Any other run can be chosen.
- The summary shows the result, time, steps and tokens of both, and which
  settings differed (model, git commit).
- The two runs' steps are lined up by name. A step only one run has, such
  as a repair call, gets its own row.
- Click a step to see how its output differs: field by field when both
  outputs are JSON, otherwise line by line.

### Evals: results per test case

![The Evals tab: one row per test case, compared with a baseline run](assets/evals.png)

One result per test case, with pass rate, score, time and cost, compared
against a baseline run so regressions stand out.

- "Compare with" picks the baseline; it defaults to the previous eval run
  of the same solution and dataset.
- Click a column header to sort, click a row for the case detail.
- A case counts as regressed or improved when it flips between pass and
  fail, or its score moves by more than 0.05.

![What failed: failed cases grouped by reason and by tag](assets/runboard-what-failed.png)

**What failed** groups the failed cases by reason and by tag, with the count
against the baseline. Click a group to see only its cases. Reasons come
from the `failures` a case reports (see [SPEC.md](SPEC.md)), or its error.

### Trends: all runs over time

![The Trends tab: readouts including input from cache, cost and rated bad, runs per day by result, run time, tokens per run, eval pass rate, model calls with cost, and why runs were rated bad](assets/runboard.png)

All runs together, per hour or per day: how many, how they came out, how
long they took, tokens per run, and eval pass rate over time.

- Pick a solution and a window, from 24 hours to everything.
- The readouts compare the window with the one just before it. "Need
  attention" is the share of finished runs that ended amber or red.
- Runs are grouped by the hour or day they started, in local time.
- Eval runs are left out of the run counts and shown in their own chart and
  table, one row per dataset and model.
- "Model calls" lists every model step in the window by model: how many,
  errors, median time, speed where the step reported it, and cost.
- Cost, cost per run, cost per good result, the share of input read from a
  prompt cache, and the share of rated runs that were rated bad sit with
  the other readouts.

### Lab: run a model call again, with changes

![The Lab tab: an editable request on the left, the new reply compared with the original on the right](assets/prompt-lab.png)

Run a recorded model call again with a changed prompt or model, against
your local Ollama, and compare the reply with the original.

- In Live, click a model step and then "Open in Lab". The system prompt,
  messages, model and settings are loaded for editing.
- Run sends the request to Ollama and streams the reply, with time to first
  token and tokens per second.
- When it finishes, "Compare with original" shows what changed against the
  recorded output.
- Each attempt is saved as a run under the solution `prompt-lab`, so
  attempts at the same step can be compared with each other in Live →
  Compare.
- A step needs its full request recorded to replay exactly (see
  `record_request` in [APP_INTEGRATION.md](APP_INTEGRATION.md)). Otherwise
  only its input is loaded and the Lab says so.
- The server is `OLLAMA_HOST` or `http://localhost:11434`, and can be
  changed in the tab. Cloud models are marked, since those requests leave
  this computer and may be charged.
- Text only for now: images in the original call are not replayed.

### The run list

The left panel lists runs, newest first.

- The dot is green, amber or red for how the run came out. A run can report
  its own outcome (`COMPLETED`, `QUARANTINED`); an amber one ran fine but
  wants a person to look.
- "Only runs needing attention" hides the green ones, and the filter box
  matches outcomes too. "Only runs rated bad" shows the ones a person
  marked down.
- A run whose program died without ending it shows as "abandoned".
- "Jump to new runs" selects each new run as it starts.
- "Open folder…" switches to another folder of run files. `RUNBOARD_DIR`
  changes the default folder for both the app and the emitters.

## Download

**macOS, Apple silicon (M1 or later), macOS 11 or newer**

1. Get `Runboard-<version>.dmg` from the
   [latest release](https://github.com/bross1207/ai-evals-runboard/releases/latest).
2. Open it and drag Runboard into Applications.
3. Start it from Launchpad or Spotlight.

The app is signed with a Developer ID and notarized by Apple, so it opens
with the usual "downloaded from the internet" prompt and nothing more.

Runboard watches `~/.runboard/runs` and starts out empty. To have something
to look at straight away, download the repository (Code → Download ZIP),
then use "Open folder…" in the app and pick its `sample-runs` folder. To
send it your own runs, see [Adding it to a solution](#adding-it-to-a-solution).

There is no download for Intel Macs, Windows or Linux yet. On those, build
it yourself: see [Run](#run) below, or
[Build it on Windows](#build-it-on-windows).

## Run

    cargo run -- sample-runs     # look at the bundled sample runs
    cargo run                    # watch ~/.runboard/runs (the default)
    cargo test

To see the Trends tab with two weeks of made-up history:

    python3 examples/make_history.py
    cargo run -- /tmp/runboard-history

Some of those runs carry a reviewer's rating, and the folder gets a
`prices.json` with made-up prices, so the feedback and cost figures have
something to show. The coding-agent runs in it use a prompt cache.

To watch a run arrive live, start `cargo run` in one terminal and in another:

    cargo run --example demo_agent           # Rust
    python3 emitters/python/demo.py          # Python
    node emitters/node/demo.mjs              # Node

The first build takes a few minutes.

## Add this to the Applications Folder

This is for a copy you build yourself; the [download](#download) is already
an app. You need [Rust](https://rustup.rs) and Apple's command line tools
(`xcode-select --install`). Then, from the project folder:

    bash scripts/bundle-macos.sh             # builds target/release/bundle/Runboard.app
    bash scripts/bundle-macos.sh --install   # also copies it into /Applications
    bash scripts/bundle-macos.sh --release   # also signs, notarizes and packs it as Runboard-<version>.dmg

The result is a normal macOS app with its own icon: open it from Launchpad
or Spotlight, keep it in the Dock, or drag it to the Desktop. Run the script
again after changing the code to rebuild it. The icon lives in `assets/`
(`icon.png` is the 1024-pixel master, `icon.icns` is what macOS uses).

`--release` is how the [download](#download) is made, and is only for
whoever publishes it: it needs an Apple Developer ID certificate and a
separate signing script that is not part of this repository
(`bash scripts/bundle-macos.sh --help` says where it is looked for). The
version in the file name comes from `Cargo.toml`.

An app opened from Finder does not see `RUNBOARD_DIR` from your shell; it
watches `~/.runboard/runs`, and "Open folder…" switches to another one.

Because you built it on your own Mac, it opens without a security warning.

## Build it on Windows

1. Install [Rust](https://rustup.rs). The installer asks to set up
   Microsoft's C++ Build Tools if they are missing; accept, since Rust needs
   them. Open a new terminal afterwards.
2. Get the code (`git clone`, or download and unzip it) and open PowerShell
   in the project folder.
3. Build and install:

       powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1 -Install

   The first build takes a few minutes.

Runboard is then in the Start Menu. It is installed for your user only, in
`%LOCALAPPDATA%\Programs\Runboard`, so no administrator rights are needed.
To remove it, delete that folder and the Start Menu shortcut. Leave out
`-Install` to only build `target\release\bundle\Runboard\Runboard.exe`, and
run the script again after changing the code.

- `-ExecutionPolicy Bypass` is there because Windows does not run downloaded
  scripts by default. It applies to this one command only.
- Run files go to `C:\Users\<you>\.runboard\runs`, the same place the
  emitters write to on Windows.
- A program you build yourself is not flagged by SmartScreen. A downloaded
  `.exe` would be, unless it were signed.
- On Windows, Runboard cannot check whether the program behind a run is
  still alive, so a run that never ended shows as abandoned only after an
  hour of silence.
- The Windows build has not been tried yet. If the script or the build
  fails, the error message is what to report.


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

## Layout

| Path | What it is |
|---|---|
| `SPEC.md` | The event format. The contract between solutions and this app. |
| `schema/event.schema.json` | The same contract as a JSON Schema. |
| `src/event.rs` | Parses one line into a typed event. |
| `src/store.rs` | Builds runs from events; eval summary and comparison. |
| `src/trends.rs` | Roll-ups across runs for the Trends tab. |
| `src/feedback.rs` | Writing a rating into a run's file, and adding a run to an eval set. |
| `src/prices.rs` | The model price list and working out what a step and a run cost. |
| `src/diff.rs` | Comparing text, JSON fields and the steps of two runs. |
| `src/lab.rs` | The Lab's work: building a request from a step, calling the model, saving the attempt. |
| `src/lab_view.rs` | The Lab tab's screen. |
| `src/host.rs` | This machine's name and whether a process is alive, for spotting abandoned runs. |
| `src/watcher.rs` | Background thread that tails the folder. |
| `src/app.rs` | The egui UI. |
| `scripts/` | `bundle-macos.sh` and `build-windows.ps1`: build and install the app. |
| `emitters/` | Emitter helpers and demos for Python and Node. |
| `examples/demo_agent.rs` | Rust emitter and live demo. |
| `examples/make_samples.py` | Regenerates `sample-runs/`. |
| `examples/make_history.py` | Writes two weeks of made-up runs, with ratings and made-up prices, for trying the Trends tab. |
| `sample-runs/` | One agent run and two comparable eval runs. |

## Ideas to extend

- Nest child steps under their parent in the timeline (`parent` is in the spec)
- A solution filter on the run list, and deleting or archiving old runs
- Lab: other providers (Claude, OpenAI, Copilot), chosen automatically from
  the recorded model name; images; running a changed prompt over a whole eval set
- A socket transport for remote agents

## Shared desktop theme

The app uses the Industrial palette and widget style from the shared crate.

The source build uses the local `industrial-egui-theme` crate. Place its source
folder as a sibling of this project (for example, `~/dev/industrial-egui-theme`)
before running Cargo or the macOS bundle script. The compiled app includes
the theme; end users of built binaries do not need the crate. The shared crate
has not yet been published to a registry.
