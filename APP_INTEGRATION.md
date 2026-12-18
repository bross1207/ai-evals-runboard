# Adding an application to Runboard

How to make one of your AI programs show up in Runboard. The program stays
the way it is; you add a few reporting calls around the work it already
does. For the exact file format, see [SPEC.md](SPEC.md).

## How the pieces connect

    your program  --appends lines-->  ~/.runboard/runs/<run id>.jsonl  <--watches--  Runboard

There is no server and nothing to register. Your program writes one small
JSON line per event into a file; Runboard notices new files and new lines
within about half a second. Either side can start first, and your program
works the same whether Runboard is open or not.

## Step 1: copy the emitter into your project

The emitter is one file with no dependencies. Copy it next to your code:

| Your program is in | Copy this file |
|---|---|
| Python | `emitters/python/runboard.py` |
| Node | `emitters/node/runboard.mjs` |
| Rust | the `Run` struct from `examples/demo_agent.rs` |
| Anything else | write lines yourself, see "Without an emitter" below |

    cp ~/dev/runboard/emitters/python/runboard.py ~/ai_prod/my-agent/

The rest of this guide uses Python. The Node emitter has the same calls;
its differences are listed at the end.

## Step 2: wrap one execution in a `Run`

A run is one execution of your program: one task, one request, one batch.
Find the function that does that and wrap its body.

Before:

```python
def handle(task):
    plan = call_model(PLAN_PROMPT + task)
    files = search_files(plan)
    return call_model(ANSWER_PROMPT + files)
```

After:

```python
from runboard import Run

def handle(task):
    with Run("my-agent", title=task[:80], model=MODEL_NAME) as run:
        plan = call_model(PLAN_PROMPT + task)
        files = search_files(plan)
        return call_model(ANSWER_PROMPT + files)
```

- `"my-agent"` is the solution name. Runboard shows it on every run of this
  program, so pick one name per program and keep it.
- `title` is the label for this particular run.
- Any other keyword (`model=`, `git_sha=`, `host=`) is stored as an
  attribute of the run.
- When the block ends, the run is marked `ok`. If an exception escapes, it
  is marked `error` with the exception message, and the exception carries on
  as before. Ctrl-C marks it `cancelled`.

Run the program now: a run appears in Runboard's left panel, with nothing
inside it yet.

## Step 3: wrap each piece of work in a step

A step is one unit of work: a model call, a tool call, a search. Steps are
what the Live tab's timeline and table show.

```python
with Run("my-agent", title=task[:80], model=MODEL_NAME) as run:

    with run.step("plan", "llm", input=PLAN_PROMPT + task) as step:
        plan, usage = call_model(PLAN_PROMPT + task)
        step.output = plan
        step.metrics = {"input_tokens": usage.input, "output_tokens": usage.output}

    with run.step("search_files", "tool", input={"query": plan}) as step:
        files = search_files(plan)
        step.output = f"{len(files)} files"
```

- First argument: a short name for what was done. Use the same name each
  time the same thing happens (`"classify"`, not `"classify ticket 7"`), so
  they group in the timeline.
- Second argument: `"llm"`, `"tool"`, `"retrieval"` or `"other"`. It sets
  the color and lane.
- `input` and `step.output` are what you see when you click the step. Text
  or any JSON-style value. Long text is cut to 16,000 characters.
- The step times itself. If the block raises, the step is recorded as an
  error and the exception continues.
- A step shows as "in progress" from the moment the block starts.

For a step inside another step (a tool call made during an agent turn),
pass the outer step's id:

```python
with run.step("turn 1", "other") as turn:
    with run.step("read_file", "tool", parent=turn.span, input=path) as step:
        ...
```

## Step 4: report tokens, cost and speed

Set `step.metrics` on model steps. These names get totals and formatting in
Runboard; use them when you have the numbers:

| Name | Meaning |
|---|---|
| `input_tokens` | tokens sent to the model |
| `output_tokens` | tokens the model generated |
| `cost_usd` | cost of the call |
| `ttft_ms` | time to first token |
| `tokens_per_sec` | generation speed |

Where the numbers come from, for the common cases:

```python
# Ollama, native API (/api/chat or /api/generate), from the final response
step.metrics = {
    "input_tokens": r["prompt_eval_count"],
    "output_tokens": r["eval_count"],
    "tokens_per_sec": round(r["eval_count"] / (r["eval_duration"] / 1e9), 1),
}

# OpenAI-style API (including Ollama's /v1 endpoint)
step.metrics = {
    "input_tokens": r.usage.prompt_tokens,
    "output_tokens": r.usage.completion_tokens,
}

# Anthropic API
step.metrics = {
    "input_tokens": r.usage.input_tokens,
    "output_tokens": r.usage.output_tokens,
}
```

Any other name works too and is charted under its own name. Include the
unit in the name (`queue_wait_ms`, `memory_mb`).

## Step 5 (optional): logs and readings

```python
run.log("warn", "No due date found on invoice 14")   # level: debug, info, warn, error
run.metric(queue_depth=9, memory_mb=412)             # a reading at this moment
```

Logs appear in the Log tab. `run.metric` is for numbers that change during
a run and don't belong to one step; they are plotted over time in Charts.

## Step 6 (optional): report evals

If the program has a test set (questions with expected answers), report it
as an eval run and Runboard's Evals tab will show pass rate and compare it
with the previous run.

```python
with Run("my-agent", run_type="eval", title="Refund policy suite",
         dataset="refunds-v2", model=MODEL_NAME) as run:
    for case in cases:
        started = time.perf_counter()
        got = answer(case.question)
        run.eval_case(
            case.id,
            passed=(got == case.expected),
            score=similarity(got, case.expected),     # optional, 0 to 1
            input=case.question, expected=case.expected, output=got,
            tags=[case.topic],                        # optional
            duration_ms=round((time.perf_counter() - started) * 1000),
        )
```

Three things make comparisons work:

- Keep `dataset` the same from run to run. Runboard compares an eval run
  with the previous one that has the same solution and dataset.
- Keep each case's id the same from run to run. Cases are matched by id.
- Put what you changed in an attribute (`model=`, `prompt_version=`), so
  you can tell the runs apart in the list.

A case counts as regressed or improved when it flips between pass and fail,
or its score moves by more than 0.05.

## Check that it works

1. Start Runboard: `cd ~/dev/runboard && cargo run` (or open the app).
2. Run your program.
3. A new run appears at the top of the left panel. Click steps in the
   timeline to see inputs and outputs.

If nothing appears:

| Check | How |
|---|---|
| Was a file written? | `ls -lt ~/.runboard/runs \| head` |
| Is Runboard watching the same folder? | The folder is shown in the app; "Open folder…" changes it. |
| Is `RUNBOARD_DIR` set in one place but not the other? | It moves the folder for whichever program sees it. An app opened from Finder does not see variables from your shell. |
| Does the file look right? | `tail -3 ~/.runboard/runs/<file>.jsonl` should show JSON lines starting with `{"v":1,` |

The emitter never raises. If it cannot write to the folder, it does
nothing, so a missing run usually means a folder or permissions problem.

## Rules

- **No secrets.** Event files are plain text on disk. Don't put API keys,
  passwords or tokens in `input`, `output`, attributes or logs. If a prompt
  or tool argument contains one, replace it before passing it in.
- One `Run` per execution. For a long-lived service, create a `Run` per
  request, not one for the life of the process.
- Each run is its own file, so several programs (or several copies of one)
  can report at the same time.
- Old runs are yours to delete: remove files from `~/.runboard/runs`.

## Node

Same idea, with these differences:

```js
import { Run } from "./runboard.mjs";

const run = new Run("my-agent", { title: task, attrs: { model: MODEL_NAME } });
try {
  const plan = await run.step("plan", "llm", { input: prompt }, async (step) => {
    const res = await callModel(prompt);
    step.output = res.text;
    step.metrics = { input_tokens: res.usage.input, output_tokens: res.usage.output };
    return res.text;
  });
  run.log("info", "Planned");
  run.metric({ queue_depth: 3 });
  run.end("ok");
} catch (err) {
  run.end("error", String(err));
  throw err;
}
```

- There is no `with`, so call `run.end(...)` yourself, as shown.
- `run.step` takes the work as a function and returns what it returns.
- Evals: `new Run("my-agent", { runType: "eval", attrs: { dataset: "refunds-v2" } })`
  and `run.evalCase("refund-01", { passed, score, input, expected, output, tags, metrics })`.

## Without an emitter

Any language can take part by appending lines to a file. A run needs a
`run.start` line first and a `run.end` line last:

```json
{"v":1,"ts":"2026-12-17T18:30:00.000Z","run":"20261217-183000-a1b2","kind":"run.start","run_type":"agent","solution":"my-agent","title":"Nightly batch"}
{"v":1,"ts":"2026-12-17T18:30:02.700Z","run":"20261217-183000-a1b2","kind":"step","name":"plan","step_type":"llm","duration_ms":2700,"status":"ok","metrics":{"input_tokens":812,"output_tokens":164}}
{"v":1,"ts":"2026-12-17T18:30:03.000Z","run":"20261217-183000-a1b2","kind":"run.end","status":"ok"}
```

The file is `~/.runboard/runs/<run id>.jsonl`, written in append mode, one
complete line at a time. SPEC.md has every field and a checklist, and
`schema/event.schema.json` can validate your output.

## Checklist

- [ ] Emitter file copied into the project
- [ ] One `Run` per execution, with a fixed solution name
- [ ] Each model call and tool call wrapped in a step with the right type
- [ ] Token counts on model steps
- [ ] Nothing secret in inputs, outputs, attributes or logs
- [ ] A run shows up in Runboard and ends as `ok`
- [ ] (Evals) fixed `dataset` name and fixed case ids
