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
//     run.setOutcome("NEEDS_REVIEW", "warn");   // optional: how it came out, in your terms
//     run.end("ok");
//   } catch (err) {
//     run.end("error", String(err));
//     throw err;
//   }
//
// Each run records the host, process id and git commit it ran on. A run still
// open when the program exits is ended as an error. Reporting never throws:
// if the events folder can't be written, calls do nothing.
//
// Unlike the Python emitter there is no "current run": pass `run` to the code
// that reports.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import crypto from "node:crypto";
import { execFileSync } from "node:child_process";

const VERSION = 1;
const MAX_TEXT = 16000;

const EMITTER = "node/2";
const openRuns = new Set();
let environment;

// Where this process is running. Worked out once, then reused.
function environmentAttrs() {
  if (!environment) {
    environment = { emitter: EMITTER, pid: process.pid, host: os.hostname() };
    try {
      const git = (...args) =>
        execFileSync("git", args, { encoding: "utf8", timeout: 2000, stdio: ["ignore", "pipe", "ignore"] }).trim();
      const sha = git("rev-parse", "--short", "HEAD");
      if (sha) environment.git_sha = sha + (git("status", "--porcelain", "--untracked-files=no") ? "+changes" : "");
    } catch {
      // not a git checkout, or git isn't installed
    }
  }
  return { ...environment };
}

// A run left open would show as "running" forever.
process.on("exit", () => {
  for (const run of [...openRuns]) run.end("error", "the program exited before this run was ended");
});

const text = (v) => (typeof v === "string" && v.length > MAX_TEXT ? v.slice(0, MAX_TEXT) + "…[truncated]" : v);

export class Run {
  constructor(solution, { runType = "agent", title, folder, attrs } = {}) {
    const stamp = new Date().toISOString().replace(/[-:]/g, "").replace("T", "-").slice(0, 15);
    this.id = `${stamp}-${crypto.randomBytes(2).toString("hex")}`;
    this.spans = 0;
    this.ended = false;
    this.outcome = undefined;
    this.outcomeLevel = undefined;
    const dir = folder ?? process.env.RUNBOARD_DIR ?? path.join(os.homedir(), ".runboard", "runs");
    try {
      fs.mkdirSync(dir, { recursive: true });
      this.fd = fs.openSync(path.join(dir, `${this.id}.jsonl`), "a");
    } catch {
      this.fd = null;
    }
    // What the caller passes wins over what was detected.
    this.emit("run.start", { run_type: runType, solution, title, attrs: { ...environmentAttrs(), ...attrs } });
    openRuns.add(this);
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
  // which it can set `output`, `metrics`, `model` and `request`. `request` is
  // the whole call ({ model, messages: [{ role, content }], params }), kept so
  // Runboard's Lab tab can run it again; leave out images and secrets. `model` names the model
  // an llm step used.
  async step(name, stepType, { input, parent, announce = true, model } = {}, fn) {
    const span = `s${++this.spans}`;
    const step = { span, output: undefined, metrics: undefined, model, request: undefined };
    if (announce) this.emit("step.start", { span, name, step_type: stepType, parent, model });
    const started = performance.now();
    const finish = (status, error) =>
      this.emit("step", {
        span, parent, name, step_type: stepType, model: step.model,
        duration_ms: Math.round((performance.now() - started) * 10) / 10,
        status, error, input: text(input), output: text(step.output), request: step.request,
        metrics: step.metrics,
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

  // For a failed case, `failures` is a list of short names of what was wrong
  // (the field, the check), so Runboard can group failures.
  evalCase(caseId, { passed, score, input, expected, output, error, tags, failures, metrics } = {}) {
    const named = (failures ?? []).map((f) => String(f).slice(0, 80)).filter((f) => f.trim()).slice(0, 30);
    this.emit("eval.case", {
      case: caseId, passed: Boolean(passed), score, input: text(input),
      expected: text(expected), output: text(output), error, tags,
      failures: named.length ? named : undefined, metrics,
    });
  }

  // How the run came out, in the solution's own words ("QUARANTINED", "sent"),
  // written when the run ends. level is "good", "warn" or "bad"; warn and bad
  // runs are flagged in Runboard even when the status is ok.
  setOutcome(outcome, level) {
    this.outcome = outcome == null ? undefined : String(outcome).slice(0, 40);
    this.outcomeLevel = ["good", "warn", "bad"].includes(level) ? level : undefined;
  }

  end(status = "ok", error) {
    if (this.ended) return;
    this.ended = true;
    this.emit("run.end", {
      status, error, outcome: this.outcome,
      outcome_level: this.outcome ? this.outcomeLevel : undefined,
    });
    if (this.fd !== null) {
      fs.closeSync(this.fd);
      this.fd = null;
    }
    openRuns.delete(this);
  }
}
