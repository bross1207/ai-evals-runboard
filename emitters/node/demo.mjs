// Demo: a pretend agent that reports to Runboard as it works.
// Start Runboard, then run this and watch the Live tab:
//
//   node emitters/node/demo.mjs          # about 20 seconds
//   node emitters/node/demo.mjs --fast   # a few seconds
//
// Events go to ~/.runboard/runs (or $RUNBOARD_DIR).

import { Run } from "./runboard.mjs";

const speed = process.argv.includes("--fast") ? 0.05 : 1;
const work = (low, high) =>
  new Promise((done) => setTimeout(done, (low + Math.random() * (high - low)) * 1000 * speed));

const run = new Run("node-demo", { title: "Draft release notes", attrs: { model: "demo-model" } });
try {
  await run.step("plan", "llm", { input: "Draft release notes from merged PRs." }, async (step) => {
    await work(1.5, 2.5);
    step.output = "1. List PRs\n2. Summarize each\n3. Assemble notes";
    step.metrics = { input_tokens: 520, output_tokens: 110, cost_usd: 0.0023 };
  });
  await run.step("list_prs", "tool", { input: { since: "v1.4.0" } }, async (step) => {
    await work(0.2, 0.5);
    step.output = "6 pull requests";
  });
  for (let n = 1; n <= 6; n++) {
    run.metric({ queue_depth: 6 - n });
    try {
      await run.step("summarize_pr", "llm", { input: `Summarize PR #${200 + n}` }, async (step) => {
        await work(0.8, 1.8);
        if (n === 3) throw new Error("rate limited");
        step.output = `PR #${200 + n}: fixes and improvements`;
        step.metrics = { input_tokens: 700 + n * 40, output_tokens: 60, cost_usd: 0.0019 };
      });
    } catch (err) {
      run.log("warn", `PR #${200 + n} skipped: ${err.message}`);
    }
  }
  run.log("info", "Release notes drafted");
  run.setOutcome("PARTIAL", "warn"); // ticket 5 was skipped
  run.end("ok");
} catch (err) {
  run.end("error", String(err));
  throw err;
}

const evals = new Run("node-demo", {
  runType: "eval", title: "Release note quality", attrs: { dataset: "notes-v1", model: "demo-model" },
});
for (const [id, score] of [["mentions-breaking-changes", 1], ["no-internal-names", 0.4], ["under-200-words", 0.9]]) {
  await work(0.3, 0.6);
  evals.evalCase(id, { passed: score >= 0.5, score, output: "…", tags: ["style"], metrics: { duration_ms: 450 } });
}
evals.end("ok");

console.log("Wrote two runs. Open Runboard to see them.");
