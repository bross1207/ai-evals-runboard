"""Writes two weeks of made-up runs, so the Trends tab has something to show.

    python3 examples/make_history.py                 # into /tmp/runboard-history
    python3 examples/make_history.py some/folder
    cargo run -- /tmp/runboard-history

The story in the data: an invoice pipeline that switched models five days
ago. Since then runs are faster, fewer need review, and the eval improved.
Deterministic: the same files every time, ending "now".

Some runs carry a reviewer's rating (Good or Bad, with a reason), and the
folder gets a prices.json so the cost figures have something to show. The
prices are made up: they stand for "what this would cost on a hosted
model", not for any provider's real price. An existing prices.json is
left alone.
"""

import json
import random
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path

folder = Path(sys.argv[1] if len(sys.argv) > 1 else "/tmp/runboard-history")
folder.mkdir(parents=True, exist_ok=True)
for old in folder.glob("*.jsonl"):
    old.unlink()

rng = random.Random(7)
# Ratings draw from their own generator, so adding them changed no run.
reviewer = random.Random(11)
now = datetime.now(timezone.utc)
DAYS = 14
SWITCH = 5  # days ago the model changed


def stamp(t):
    return t.isoformat(timespec="milliseconds").replace("+00:00", "Z")


class Writer:
    def __init__(self, start):
        self.id = start.strftime("%Y%m%d-%H%M%S-") + f"{rng.randrange(16**4):04x}"
        self.lines = []

    def emit(self, t, kind, **fields):
        event = {"v": 1, "ts": stamp(t), "run": self.id, "kind": kind}
        event.update({k: v for k, v in fields.items() if v is not None})
        self.lines.append(json.dumps(event, ensure_ascii=False))

    def rate(self, ended, rating, reason=None, note=None):
        """A reviewer's verdict, given some hours after the run ended."""
        at = min(ended + timedelta(hours=reviewer.uniform(0.5, 20)), now - timedelta(minutes=1))
        self.emit(max(at, ended), "feedback", rating=rating, reason=reason, note=note)

    def save(self):
        (folder / f"{self.id}.jsonl").write_text("\n".join(self.lines) + "\n", encoding="utf-8")


def invoice_fields(number, new_model, review):
    """What the extraction step returned. A document under review has a tax
    that doesn't add up; the older model also leaves payment terms empty."""
    subtotal = 1000.0 + 37.5 * (number % 40)
    tax = round(subtotal * 0.08, 2)
    return {"invoice_number": f"NW-2026-{number:05}", "vendor_name": "Northwind Supply Co.", "currency": "USD",
            "payment_terms": "Net 30" if new_model else None, "subtotal": subtotal,
            "tax_amount": round(tax - 18.0, 2) if review else tax, "total_amount": round(subtotal + tax, 2),
            "line_items": [{"description": "Bearings, sealed", "quantity": 4, "amount": round(subtotal * 0.6, 2)},
                           {"description": "Freight", "quantity": 1, "amount": round(subtotal * 0.4, 2)}]}


def document_run(start, model, new_model, number, force=None):
    """`force`: "review" or "clean" to fix how the run comes out (used for re-runs)."""
    w = Writer(start)
    w.emit(start, "run.start", run_type="agent", solution="invoice-extraction",
           title=f"inbox/invoice-{number:04}.pdf", attrs={"text_model": model, "git_sha": "4c1e9a7" if new_model else "b02f3d1"})
    t = start + timedelta(seconds=0.3)
    w.emit(t, "step", name="load", step_type="other", duration_ms=300, status="ok", output="text route, 1 page(s)")
    t += timedelta(seconds=0.4)
    roll = rng.random()
    if force is None and roll < 0.04:
        w.emit(t, "step", name="guard", step_type="other", duration_ms=400, status="ok",
               output={"flagged": True, "score": 0.998})
        w.emit(t, "log", level="warn", message="QUARANTINED: injection score 0.998")
        w.emit(t, "run.end", status="ok", outcome="QUARANTINED", outcome_level="warn")
        return w.save()
    w.emit(t, "step", name="guard", step_type="other", duration_ms=400, status="ok",
           output={"flagged": False, "score": 0.01})

    seconds = rng.gauss(22, 5) if new_model else rng.gauss(41, 9)
    if rng.random() < 0.06:
        seconds *= 3  # a long invoice
    seconds = max(6.0, seconds)
    tokens_in = int(rng.gauss(2600, 500))
    tokens_out = int(rng.gauss(520, 120))
    failed = force is None and rng.random() < (0.02 if new_model else 0.05)
    t += timedelta(seconds=seconds)
    if failed:
        w.emit(t, "step", name="first_read", step_type="llm", model=model, duration_ms=round(seconds * 1000), status="error",
               error="LLMError: timed out after 300s")
        w.emit(t, "log", level="error", message="extract: LLMError: timed out after 300s")
        w.emit(t, "run.end", status="error", error="extract: LLMError: timed out after 300s",
               outcome="FAILED", outcome_level="bad")
        return w.save()
    speed = rng.gauss(34, 3) if new_model else rng.gauss(19, 2)
    w.emit(t, "step", name="first_read", step_type="llm", model=model, duration_ms=round(seconds * 1000), status="ok",
           metrics={"input_tokens": tokens_in, "output_tokens": tokens_out, "tokens_per_sec": round(speed, 1),
                    "ttft_ms": round(rng.gauss(900 if new_model else 2100, 200))})
    review = rng.random() < (0.10 if new_model else 0.24)
    if force is not None:
        review = force == "review"
    w.emit(t, "step", name="extract", step_type="other", duration_ms=40, status="ok",
           output=invoice_fields(number, new_model, review))
    if review:
        repair = seconds * 0.6
        t += timedelta(seconds=repair)
        w.emit(t, "step", name="repair", step_type="llm", model=model, duration_ms=round(repair * 1000), status="ok",
               metrics={"input_tokens": tokens_in + 700, "output_tokens": tokens_out})
        w.emit(t, "log", level="warn", message="line items sum to 3150.00 but subtotal is 3420.00")
        w.emit(t, "run.end", status="ok", outcome="NEEDS_REVIEW", outcome_level="warn")
        # About half the flagged runs got looked at. The older model's
        # habit of leaving payment terms empty shows up in the reasons.
        if reviewer.random() < 0.55:
            if not new_model and reviewer.random() < 0.6:
                w.rate(t, "bad", "payment terms missing")
            elif reviewer.random() < 0.75:
                w.rate(t, "bad", "line items don't add up",
                       "Freight was read as 40% of the subtotal; the PDF says 270.00.")
            else:
                w.rate(t, "good", note="The invoice itself is wrong; flagging it was right.")
    else:
        w.emit(t, "run.end", status="ok", outcome="COMPLETED", outcome_level="good")
        roll = reviewer.random()
        if roll < 0.04:
            w.rate(t, "bad", "wrong due date")
        elif roll < 0.16:
            w.rate(t, "good")
    w.save()


def eval_run(start, model, right):
    w = Writer(start)
    w.emit(start, "run.start", run_type="eval", solution="invoice-extraction", title="Extraction accuracy",
           attrs={"dataset": "golden", "model": model})
    t = start
    for n in range(1, 9):
        t += timedelta(seconds=rng.uniform(15, 45))
        passed = n <= right
        route = "vision" if n in (6, 7) else "text"
        # The vision cases miss payment_terms most often; subtotal now and then.
        wrong = ["payment_terms"] + (["subtotal"] if n % 2 else []) if route == "vision" else ["due_date"]
        expected = {"invoice_number": f"INV-{1000 + n}", "payment_terms": "Net 30", "subtotal": 3150.0, "due_date": "2026-04-04"}
        got = {**expected, **({} if passed else {name: None for name in wrong})}
        w.emit(t, "eval.case", case=f"inv-{n:03}", passed=passed, score=1.0 if passed else round(rng.uniform(0.7, 0.95), 2),
               tags=[route], failures=None if passed else wrong, expected=expected, output=got,
               metrics={"duration_ms": rng.randrange(15000, 45000)})
    w.emit(t, "run.end", status="ok")
    w.save()


number = 0
for day in range(DAYS, -1, -1):
    new_model = day < SWITCH
    model = "qwen3.8:27b" if new_model else "qwen2.5-coder:32b"
    for _ in range(rng.randrange(9, 19) if day else 6):
        # Working hours, and never in the future.
        start = now - timedelta(days=day) + timedelta(hours=rng.uniform(-9, 0))
        if start > now - timedelta(minutes=5):
            start = now - timedelta(minutes=rng.uniform(5, 300))
        number += 1
        document_run(start, model, new_model, number)

# A few documents that needed review under the old model, run again today
# with the new one: same title, so Compare lines the two runs up.
for n, doc in enumerate((9001, 9002, 9003)):
    document_run(now - timedelta(days=8, hours=n), "qwen2.5-coder:32b", False, doc, force="review")
    document_run(now - timedelta(hours=3, minutes=10 * n), "qwen3.8:27b", True, doc, force="clean")

for days_ago, model, right in [(13, "qwen2.5-coder:32b", 5), (9, "qwen2.5-coder:32b", 6), (6, "qwen2.5-coder:32b", 6),
                               (4.8, "qwen3.8:27b", 7), (2, "qwen3.8:27b", 7), (0.2, "qwen3.8:27b", 8)]:
    eval_run(now - timedelta(days=days_ago), model, right)

# A small second solution, so the solution picker has a choice.
for n in range(24):
    start = now - timedelta(days=rng.uniform(0, DAYS))
    w = Writer(start)
    w.emit(start, "run.start", run_type="agent", solution="coding-agent", title=f"Task {n + 1}", attrs={"model": "qwen3.8:27b"})
    seconds = rng.uniform(40, 400)
    t = start + timedelta(seconds=seconds)
    # An agent resends its growing conversation every turn, so most of what
    # it sends is read from the prompt cache. input_tokens is only the part
    # charged at the normal rate.
    sent, out = rng.randrange(8000, 40000), rng.randrange(500, 4000)
    from_cache = round(sent * reviewer.uniform(0.55, 0.85))
    newly_cached = round((sent - from_cache) * reviewer.uniform(0.3, 0.6))
    w.emit(t, "step", name="turn", step_type="llm", duration_ms=round(seconds * 1000), status="ok",
           metrics={"input_tokens": sent - from_cache - newly_cached, "output_tokens": out,
                    "cache_read_tokens": from_cache, "cache_write_tokens": newly_cached})
    w.emit(t, "run.end", status="ok" if rng.random() > 0.15 else "error")
    w.save()

# Made-up prices, in dollars per million tokens, so Trends has costs to show.
prices = folder / "prices.json"
if not prices.exists():
    prices.write_text(json.dumps({
        "qwen3.8:27b": {"input": 0.40, "output": 1.20, "cache_read": 0.04, "cache_write": 0.50},
        "qwen2.5-coder:32b": {"input": 0.90, "output": 0.90},
    }, indent=2) + "\n", encoding="utf-8")

print(f"Wrote {len(list(folder.glob('*.jsonl')))} runs to {folder}")
