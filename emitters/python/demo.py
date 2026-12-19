"""Demo: a pretend agent that reports to Runboard as it works, then a small
eval run. Start Runboard, then run this and watch the Live tab:

    python3 emitters/python/demo.py          # about 30 seconds
    python3 emitters/python/demo.py --fast   # a few seconds

Events go to ~/.runboard/runs (or $RUNBOARD_DIR).
"""

import random
import sys
import time

from runboard import Run

speed = 0.05 if "--fast" in sys.argv else 1.0


def work(low, high):
    time.sleep(random.uniform(low, high) * speed)


with Run("python-demo", title="Summarize support tickets", model="demo-model") as run:
    with run.step("plan", "llm", input="Summarize today's tickets by theme.") as step:
        work(1.5, 2.5)
        step.output = "1. Fetch tickets\n2. Classify each\n3. Write summary"
        step.metrics = {"input_tokens": 640, "output_tokens": 120, "cost_usd": 0.0027}

    with run.step("fetch_tickets", "tool", input={"since": "today"}) as step:
        work(0.3, 0.6)
        step.output = "8 tickets"

    for n in range(1, 9):
        run.metric(queue_depth=9 - n, tokens_per_sec=round(random.uniform(30, 45), 1))
        try:
            with run.step("classify", "llm", input=f"Classify ticket {n}") as step:
                work(0.8, 2.0)
                if n == 5:
                    raise TimeoutError("model did not answer in time")
                step.output = random.choice(["billing", "shipping", "login", "other"])
                step.metrics = {"input_tokens": random.randint(300, 500),
                                "output_tokens": random.randint(5, 20), "cost_usd": 0.0012}
        except TimeoutError as err:
            run.log("warn", f"Ticket {n} skipped: {err}")

    with run.step("write_summary", "llm", input="Write the summary.") as step:
        work(2.0, 3.0)
        step.output = "Most tickets today were about billing."
        step.metrics = {"input_tokens": 1500, "output_tokens": 180, "cost_usd": 0.0072}
    run.log("info", "Summary written")
    run.set_outcome("PARTIAL", "warn")  # ticket 5 was skipped

with Run("python-demo", run_type="eval", title="Ticket classifier check",
         dataset="tickets-v1", model="demo-model") as run:
    for n, (question, expected) in enumerate(
            [("I was charged twice", "billing"), ("Package never came", "shipping"),
             ("Can't sign in", "login"), ("Where's my refund", "billing")], start=1):
        started = time.perf_counter()
        work(0.4, 0.9)
        got = expected if n != 4 else "shipping"
        run.eval_case(f"ticket-{n:02}", passed=got == expected, input=question, expected=expected,
                      output=got, tags=[expected],
                      duration_ms=round((time.perf_counter() - started) * 1000))

print("Wrote two runs. Open Runboard to see them.")
