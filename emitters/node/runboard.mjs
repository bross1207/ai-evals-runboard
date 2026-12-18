// Runboard event emitter for Node.js. No dependencies. See SPEC.md.
//
//   import { Run } from "./runboard.mjs";
//
//   const run = new Run("my-agent", { title: "Summarize inbox", attrs: { model: "qwen3-coder" } });
//   try {
//     const text = await run.step("plan", "llm", { input: prompt }, async (step) => {
//       const res = await callModel(prompt);
//       step.output = res.text;
//       step.metrics = { input_tokens: res.usage.input, output_tokens: res.usage.output };
//       return res.text;
//     });
//     run.log("warn", "No due date found");
//     run.metric({ queue_depth: 14 });
//     run.end("ok");
//   } catch (err) {
//     run.end("error", String(err));
//     throw err;
//   }
//
// Reporting never throws: if the events folder can't be written, calls do nothing.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import crypto from "node:crypto";

const VERSION = 1;
const MAX_TEXT = 16000;

const text = (v) => (typeof v === "string" && v.length > MAX_TEXT ? v.slice(0, MAX_TEXT) + "…[truncated]" : v);

export class Run {
  constructor(solution, { runType = "agent", title, folder, attrs } = {}) {
    const stamp = new Date().toISOString().replace(/[-:]/g, "").replace("T", "-").slice(0, 15);
    this.id = `${stamp}-${crypto.randomBytes(2).toString("hex")}`;
    this.spans = 0;
    this.ended = false;
    const dir = folder ?? process.env.RUNBOARD_DIR ?? path.join(os.homedir(), ".runboard", "runs");
    try {
      fs.mkdirSync(dir, { recursive: true });
      this.fd = fs.openSync(path.join(dir, `${this.id}.jsonl`), "a");
    } catch {
      this.fd = null;
    }
    this.emit("run.start", { run_type: runType, solution, title, attrs });
  }

  // Writes one event. Fields that are undefined or null are left out.
  emit(kind, fields = {}) {
    if (this.fd === null) return;
    const event = { v: VERSION, ts: new Date().toISOString(), run: this.id, kind };
    for (const [k, v] of Object.entries(fields)) if (v !== undefined && v !== null) event[k] = v;
    try {
      fs.writeSync(this.fd, JSON.stringify(event) + "\n");
    } catch {
      this.fd = null;
    }
  }

  // Times `fn` and emits a step when it settles. `fn` receives an object on
  // which it can set `output` and `metrics`.
  async step(name, stepType, { input, parent, announce = true } = {}, fn) {
    const span = `s${++this.spans}`;
    const step = { span, output: undefined, metrics: undefined };
    if (announce) this.emit("step.start", { span, name, step_type: stepType, parent });
    const started = performance.now();
    const finish = (status, error) =>
      this.emit("step", {
        span, parent, name, step_type: stepType,
        duration_ms: Math.round((performance.now() - started) * 10) / 10,
        status, error, input: text(input), output: text(step.output), metrics: step.metrics,
      });
    try {
      const result = await fn(step);
      finish("ok");
      return result;
    } catch (err) {
      finish("error", String(err?.message ?? err));
      throw err;
    }
  }

  log(level, message) {
    this.emit("log", { level, message: String(message) });
  }

  metric(metrics) {
    this.emit("metric", { metrics });
  }

  evalCase(caseId, { passed, score, input, expected, output, error, tags, metrics } = {}) {
    this.emit("eval.case", {
      case: caseId, passed: Boolean(passed), score, input: text(input),
      expected: text(expected), output: text(output), error, tags, metrics,
    });
  }

  end(status = "ok", error) {
    if (this.ended) return;
    this.ended = true;
    this.emit("run.end", { status, error });
    if (this.fd !== null) {
      fs.closeSync(this.fd);
      this.fd = null;
    }
  }
}
