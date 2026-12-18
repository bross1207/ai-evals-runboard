"""Runboard event emitter for Python. No dependencies. See SPEC.md.

    from runboard import Run

    with Run("my-agent", title="Summarize inbox", model="qwen3-coder") as run:
        with run.step("plan", "llm", input=prompt) as step:
            text, usage = call_model(prompt)
            step.output = text
            step.metrics = {"input_tokens": usage.input, "output_tokens": usage.output}
        run.log("warn", "No due date found")
        run.metric(queue_depth=14)

Eval runs:

    with Run("my-agent", run_type="eval", title="Refund policy suite",
             dataset="refunds-v2", model="qwen3-coder") as run:
        run.eval_case("refund-01", passed=True, score=0.9, input=q, expected=a, output=got)

Reporting never raises: if the events folder can't be written, calls do nothing.
"""

import json
import os
import secrets
import time
from datetime import datetime, timezone
from pathlib import Path

VERSION = 1
MAX_TEXT = 16_000


def _now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


def _text(value):
    """Strings are cut to MAX_TEXT; other JSON values pass through unchanged."""
    if isinstance(value, str) and len(value) > MAX_TEXT:
        return value[:MAX_TEXT] + "…[truncated]"
    return value


class Run:
    def __init__(self, solution, run_type="agent", title=None, folder=None, **attrs):
        self.id = datetime.now(timezone.utc).strftime("%Y%m%d-%H%M%S-") + secrets.token_hex(2)
        self._spans = 0
        self._ended = False
        folder = Path(folder or os.environ.get("RUNBOARD_DIR") or Path.home() / ".runboard" / "runs")
        try:
            folder.mkdir(parents=True, exist_ok=True)
            self._file = open(folder / f"{self.id}.jsonl", "a", encoding="utf-8")
        except OSError:
            self._file = None
        self.emit("run.start", run_type=run_type, solution=solution, title=title, attrs=attrs or None)

    def emit(self, kind, **fields):
        """Writes one event. Fields set to None are left out."""
        if self._file is None:
            return
        event = {"v": VERSION, "ts": _now(), "run": self.id, "kind": kind}
        event.update({k: v for k, v in fields.items() if v is not None})
        try:
            self._file.write(json.dumps(event, ensure_ascii=False, default=str) + "\n")
            self._file.flush()
        except (OSError, ValueError):
            self._file = None

    def step(self, name, step_type="other", input=None, parent=None, announce=True):
        """Context manager that times a step and emits it when the block exits."""
        self._spans += 1
        return Step(self, f"s{self._spans}", name, step_type, input, parent, announce)

    def log(self, level, message):
        self.emit("log", level=level, message=str(message))

    def metric(self, **metrics):
        self.emit("metric", metrics=metrics)

    def eval_case(self, case, passed, score=None, input=None, expected=None, output=None,
                  error=None, tags=None, **metrics):
        self.emit("eval.case", case=case, passed=bool(passed), score=score, input=_text(input),
                  expected=_text(expected), output=_text(output), error=error, tags=tags,
                  metrics=metrics or None)

    def end(self, status="ok", error=None):
        if self._ended:
            return
        self._ended = True
        self.emit("run.end", status=status, error=error)
        if self._file is not None:
            self._file.close()
            self._file = None

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        if exc_type is None:
            self.end("ok")
        elif issubclass(exc_type, KeyboardInterrupt):
            self.end("cancelled")
        else:
            self.end("error", f"{exc_type.__name__}: {exc}")
        return False


class Step:
    def __init__(self, run, span, name, step_type, input, parent, announce):
        self.run, self.span, self.name, self.step_type = run, span, name, step_type
        self.input, self.parent = input, parent
        self.output = None
        self.metrics = None
        if announce:
            run.emit("step.start", span=span, name=name, step_type=step_type, parent=parent)
        self._started = time.perf_counter()

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        self.run.emit(
            "step",
            span=self.span,
            parent=self.parent,
            name=self.name,
            step_type=self.step_type,
            duration_ms=round((time.perf_counter() - self._started) * 1000, 1),
            status="ok" if exc_type is None else "error",
            error=None if exc_type is None else f"{exc_type.__name__}: {exc}",
            input=_text(self.input),
            output=_text(self.output),
            metrics=self.metrics,
        )
        return False
