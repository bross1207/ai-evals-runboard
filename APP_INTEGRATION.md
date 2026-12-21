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
    plan = make_plan(task)
    files = search_files(plan)
    return answer(task, files)
```

After:

```python
from runboard import Run

def handle(task):
    with Run("my-agent", title=task[:80], model=MODEL_NAME):
        plan = make_plan(task)
        files = search_files(plan)
        return answer(task, files)
```

- `"my-agent"` is the solution name. Runboard shows it on every run of this
  program, so pick one name per program and keep it.
- `title` is the label for this particular run.
- Any other keyword (`model=`, `prompt_version=`) is stored as an attribute
  of the run. The host name, process id and git commit are recorded for you.
- When the block ends, the run is marked `ok`. If an exception escapes, it
  is marked `error` with the exception message, and the exception carries on
  as before. Ctrl-C marks it `cancelled`. If the program exits with the run
  still open, it is ended as an error; if the program is killed outright,
  Runboard notices the process is gone and shows the run as abandoned.

Run the program now: a run appears in Runboard's left panel, with nothing
inside it yet.

## Step 3: mark each piece of work as a step

A step is one unit of work: a model call, a tool call, a search. Steps are
what the Live tab's timeline and table show.

While a `with Run(...)` block is open, any function can report to it. You
don't pass the run around. The shortest way is a decorator:

```python
import runboard

@runboard.step("plan", "llm")
def make_plan(task):
    ...

@runboard.step("search_files", "tool")
def search_files(plan):
    ...
```

Use a block when you want to record what went in and what came out:

```python
def answer(task, files):
    prompt = ANSWER_PROMPT + files
    with runboard.step("answer", "llm", input=prompt, model=MODEL_NAME) as step:
        response = client.chat(model=MODEL_NAME, messages=[...])
        step.output = response.text
        step.usage_from(response)
        return response.text
```

- First argument: a short name for what was done. Use the same name each
  time the same thing happens (`"classify"`, not `"classify ticket 7"`), so
  they group in the timeline. `@runboard.step` with no arguments uses the
  function's name.
- Second argument: `"llm"`, `"tool"`, `"retrieval"` or `"other"`. It sets
  the color and lane.
- `input` and `step.output` are what you see when you click the step. Text
  or any JSON-style value. Long text is cut to 16,000 characters.
- A step opened inside another step becomes its child automatically.
- The step times itself. If the block raises, the step is recorded as an
  error and the exception continues.
- Called when no run is open (a unit test, a script), all of this does
  nothing, so instrumented functions still work everywhere.

`@runboard.step("name", capture=True)` also records the function's arguments
and return value. Leave it off for functions that are passed secrets.

**Threads.** A worker thread doesn't know which run is open. Wrap what you
hand to it: `pool.submit(runboard.bind(work), item)`. Reporting from
several threads into one run is safe.

**Async.** `async with Run(...)`, `async with runboard.step(...)` and the
decorator on `async def` functions all work.

## Step 4: report tokens, speed and the model

On a model step, give the model's name and the response:

```python
with runboard.step("answer", "llm", input=prompt, model="qwen3.8:27b") as step:
    response = client.chat(...)
    step.output = response.text
    step.usage_from(response)
```

`usage_from` reads token counts from the response shapes of Ollama's native
API, OpenAI-style APIs (including Ollama's `/v1` endpoint and llama.cpp) and
Anthropic's, as a dict or an SDK object. Ollama's native API also gives the
generation speed. For anything else, set the numbers yourself:

```python
step.set_usage(input_tokens=812, output_tokens=164, cost_usd=0.0031)
```

With prompt caching, `usage_from` also records the tokens read from and
written to the cache, and makes `input_tokens` the part charged at the
normal rate whichever way the provider counts. That is what lets Runboard
work out the right cost from your price list; the README's Cost section
has the exact rules. Setting the numbers yourself:

```python
step.set_usage(input_tokens=21, output_tokens=393,
               cache_read_tokens=188086, cache_write_tokens=500, cache_write_1h_tokens=200)
```

If the call is billed in a way a price list can't express (a batch
discount, a long-prompt or regional surcharge, per-request tool fees),
work the cost out yourself and pass `cost_usd`. Runboard then uses your
number as is.

When you stream the reply, mark the first chunk and the step records time
to first token and tokens per second:

```python
with runboard.step("answer", "llm", model=MODEL_NAME) as step:
    for chunk in client.stream(...):
        step.first_token()          # only the first call counts
        text += chunk
    step.set_usage(output_tokens=count)
```

To be able to run a call again later with a changed prompt or model
(Runboard's Lab tab), record the whole request too:

```python
messages = [{"role": "system", "content": SYSTEM_PROMPT}, {"role": "user", "content": prompt}]
with runboard.step("answer", "llm", input=prompt, model=MODEL_NAME) as step:
    response = client.chat(model=MODEL_NAME, messages=messages, temperature=0)
    step.record_request(messages, temperature=0)
    step.output = response.text
    step.usage_from(response)
```

- `input` stays what you read in the step's detail; the request is what
  gets replayed. A long system prompt is written to the file once per run,
  however many calls use it.
- Images are left out, so a replayed vision call only has its text.
- The request is stored as plain text like everything else. If it can hold
  secrets or personal data you would not want on disk, don't record it.

Name the model on the step whenever a run uses more than one. The Trends
tab's "Model calls" table groups by it. These metric names get totals and
formatting in Runboard:

| Name | Meaning |
|---|---|
| `input_tokens` | tokens sent to the model at its normal input rate (not counting cached ones) |
| `cache_read_tokens` | tokens sent that were read from the provider's prompt cache |
| `cache_write_tokens` | tokens sent that were stored in the provider's prompt cache |
| `cache_write_1h_tokens` | the part of `cache_write_tokens` stored for one hour |
| `output_tokens` | tokens the model generated |
| `cost_usd` | cost of the call |
| `ttft_ms` | time to first token |
| `tokens_per_sec` | generation speed |

Any other name works too and is charted under its own name. Include the
unit in the name (`queue_wait_ms`, `memory_mb`).

## Step 5 (optional): logs and readings

```python
runboard.log("warn", "No due date found on invoice 14")   # level: debug, info, warn, error
runboard.metric(queue_depth=9, memory_mb=412)             # a reading at this moment
```

Logs appear in the Log tab. `runboard.metric` is for numbers that change
during a run and don't belong to one step; they are plotted over time in
Charts.

## Step 6 (optional): say how the run came out

A run's status only says whether the program ran. If your program has its
own result states, report them, so a run that worked but needs a person
doesn't look the same as one that is done:

```python
with Run("my-agent", title=task[:80]):
    result = handle(task)
    runboard.set_outcome("NEEDS_REVIEW", "warn")    # or ("COMPLETED", "good"), ("REJECTED", "bad")
```

- The first argument is your label. Keep to a small fixed set; Runboard
  counts and charts runs by label in the Trends tab.
- The second is `"good"`, `"warn"` or `"bad"`. Warn and bad runs get an
  amber or red dot in the run list and count as "needing attention".
- A run that raises is an error whatever outcome was set.

## Step 7 (optional): report evals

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
            failures=wrong_fields(got, case.expected),  # optional: what was wrong, as short names
            duration_ms=round((time.perf_counter() - started) * 1000),
        )
```

`failures` is what lets Runboard say what an eval mostly fails on. Give
names that repeat across cases: the field that was wrong (`"payment_terms"`),
the check that failed (`"cites a recall"`). Not a sentence about one case;
that belongs in `output`. The Evals tab groups failed cases by these names
and by tag, and clicking a group shows its cases.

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
A run with no steps usually means the steps ran on another thread (see
"Threads" in step 3) or outside the `with Run(...)` block.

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
- There is no "current run": pass `run` to the functions that report.
- Name the model with the `model` option: `run.step("plan", "llm", { input, model }, fn)`.
- `run.step` takes the work as a function and returns what it returns.
- Outcome: `run.setOutcome("NEEDS_REVIEW", "warn")` before `run.end(...)`.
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
- [ ] Each model call and tool call marked as a step with the right type
- [ ] Token counts and the model name on model steps
- [ ] The full request recorded on model steps, if you want to replay them in the Lab
- [ ] Nothing secret in inputs, outputs, attributes or logs
- [ ] An outcome and level set, if the program has its own result states
- [ ] A run shows up in Runboard and ends as `ok`
- [ ] (Evals) fixed `dataset` name and fixed case ids
