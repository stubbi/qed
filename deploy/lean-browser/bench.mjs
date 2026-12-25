// Check every course file with the browser build of Lean under Node.js, and measure it
// (docs/decisions/0060-lean-in-the-browser.md, "Budgets").
//
//   node deploy/lean-browser/bench.mjs <bundle-dir> <course-files.json> [result.json]
//
// <course-files.json> comes from `cargo run -p qed-web --example course_files`: each task's file
// as QED composes it, with the video's solution and with the starter. Every file is checked
// twice in one session, as a learner checks again after each edit. Prints one line per check and
// a summary, writes the numbers to [result.json], and exits 1 when Lean stops or a solution is
// not accepted: an error or `sorry`, or for a task that expects an error (`require.error`), no
// error whose first line is the expected text, as `learn_rules` compares it. The budgets are
// reported, not enforced.

import { createRequire } from "node:module";
import { readFileSync, writeFileSync, appendFileSync } from "node:fs";
import path from "node:path";

const [bundle, filesPath, resultPath] = process.argv.slice(2);
if (!bundle || !filesPath) {
  console.error("usage: node bench.mjs <bundle-dir> <course-files.json> [result.json]");
  process.exit(2);
}
const dir = path.resolve(bundle);
const manifest = JSON.parse(readFileSync(path.join(dir, "manifest.json"), "utf8"));
const files = JSON.parse(readFileSync(filesPath, "utf8"));
const budgets = { bootMs: 4000, checkP95Ms: 1000, memoryMiB: 1024, downloadMiB: 50 };

const log = [];
const t0 = performance.now();
const createQedLean = createRequire(import.meta.url)(path.join(dir, "qedlean.js"));
const lean = await createQedLean({
  print: (s) => log.push(s),
  printErr: (s) => {
    log.push(s);
    console.error(s);
  },
});
const loadedMs = performance.now() - t0;

function call(name, ...args) {
  const ptrs = [];
  const cargs = args.map((a) => {
    if (typeof a !== "string") return a;
    const n = lean.lengthBytesUTF8(a) + 1;
    const p = lean._malloc(n);
    lean.stringToUTF8(a, p, n);
    ptrs.push(p);
    return p;
  });
  const out = lean[name](...cargs);
  ptrs.forEach((p) => lean._free(p));
  const s = lean.UTF8ToString(out);
  lean._qed_free(out);
  return JSON.parse(s);
}

// the bundle's library, under /home or /tmp, which qed_init mounts from the real file system
const workers = manifest.variant === "threads" ? 4 : 0;
const init = call("_qed_init", path.join(dir, "lib"), workers);
if (init.error) {
  console.error("boot failed:", init, log.slice(-20).join("\n"));
  process.exit(1);
}
const bootMs = performance.now() - t0;
console.log(`boot ${bootMs.toFixed(0)} ms (load ${loadedMs.toFixed(0)}, runtime ${init.initMs}, import ${init.importMs})`);

const isSorry = (m) => m.severity === "warning" && /declaration uses 'sorry'/.test(m.text);
const results = [];
let failed = 0;
for (const round of [1, 2]) {
  for (const f of files) {
    const start = performance.now();
    const r = call("_qed_check", JSON.stringify({
      file: f.file, module: "Main", line: f.line, column: f.column, heartbeats: 200000,
    }));
    const ms = performance.now() - start;
    const msgs = r.messages ?? [];
    const errors = msgs.filter((m) => m.severity === "error");
    const expected = (m) =>
      (f.error.includes("\n") ? m.text : m.text.split("\n")[0]).trim() === f.error.trim();
    const accepted = !r.error &&
      (f.error ? errors.some(expected) : errors.length === 0 && !msgs.some(isSorry));
    const bad = f.variant === "solution" && !accepted;
    if (bad) failed++;
    const tasks = call("_qed_tasks");
    results.push({ round, task: f.task, variant: f.variant, ms, elabMs: r.elabMs, accepted,
      errors: errors.length, goals: (r.goals ?? []).length, queued: tasks.queued, run: tasks.run,
      error: r.error ?? null });
    const first = errors[0] ?? msgs.find(isSorry);
    console.log(`${bad ? "FAIL" : "ok  "} ${round} ${f.task} ${f.variant} ${ms.toFixed(0)} ms` +
      ` ${accepted ? "accepted" : "not accepted"}` + (first ? ` (${first.line}: ${first.text.split("\n")[0].slice(0, 100)})` : "") +
      (r.error ? ` [${r.error}: ${r.text}]` : ""));
  }
}

const sorted = (xs) => [...xs].sort((a, b) => a - b);
const pct = (xs, p) => sorted(xs)[Math.min(xs.length - 1, Math.floor((p / 100) * xs.length))];
const warm = results.filter((r) => r.round === 2).map((r) => r.ms);
const all = results.map((r) => r.ms);
const memoryMiB = lean.HEAPU8.buffer.byteLength / (1 << 20);
const dl = manifest.download;
const kind = dl["lib.tar"].brotli ? "brotli" : "gzip";
const downloadMiB = (dl["qedlean.wasm"][kind] + dl["lib.tar"][kind]) / (1 << 20);
const summary = {
  variant: manifest.variant,
  lean: manifest.lean.tag,
  checks: results.length,
  bootMs: Math.round(bootMs),
  importMs: init.importMs,
  firstCheckMs: Math.round(results[0]?.ms ?? 0),
  checkP50Ms: Math.round(pct(all, 50)),
  checkP95Ms: Math.round(pct(all, 95)),
  warmP95Ms: Math.round(pct(warm, 95)),
  checkMaxMs: Math.round(Math.max(...all)),
  memoryMiB: Math.round(memoryMiB),
  rssMiB: Math.round(process.memoryUsage().rss / (1 << 20)),
  downloadMiB: Number(downloadMiB.toFixed(1)),
  download: kind,
  solutionsNotAccepted: failed,
  tasksQueuedAtEnd: results.at(-1)?.queued ?? 0,
};
const verdicts = {
  boot: summary.bootMs <= budgets.bootMs,
  checkP95: summary.checkP95Ms <= budgets.checkP95Ms,
  memory: summary.memoryMiB <= budgets.memoryMiB,
  download: summary.downloadMiB <= budgets.downloadMiB,
};
console.log(JSON.stringify(summary, null, 1));
for (const [k, ok] of Object.entries(verdicts)) {
  console.log(`budget ${k}: ${ok ? "within" : "OVER"}`);
}
if (resultPath) writeFileSync(resultPath, JSON.stringify({ summary, budgets, verdicts, results }, null, 1));
if (process.env.GITHUB_STEP_SUMMARY) {
  const row = (k, v, b) => `| ${k} | ${v} | ${b ?? ""} |`;
  appendFileSync(process.env.GITHUB_STEP_SUMMARY, [
    `### Lean in the browser: ${summary.variant}, Node ${process.version}`, "",
    "| measure | value | budget |", "| --- | --- | --- |",
    row("boot", `${summary.bootMs} ms (import ${summary.importMs} ms)`, `${budgets.bootMs} ms`),
    row("first check", `${summary.firstCheckMs} ms`),
    row("check p50 / p95", `${summary.checkP50Ms} / ${summary.checkP95Ms} ms`, `p95 ${budgets.checkP95Ms} ms`),
    row("second round p95", `${summary.warmP95Ms} ms`),
    row("slowest check", `${summary.checkMaxMs} ms`),
    row("wasm memory", `${summary.memoryMiB} MiB`, `${budgets.memoryMiB} MiB`),
    row(`download (${kind})`, `${summary.downloadMiB} MiB`, `${budgets.downloadMiB} MiB`),
    row("solutions not accepted", summary.solutionsNotAccepted, "0"),
    row("tasks queued at the end", summary.tasksQueuedAtEnd),
    "", "",
  ].join("\n"));
}
process.exit(failed ? 1 : 0);
