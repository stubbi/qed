// The smoke test of QED's course judge as WebAssembly (`qed-learn-wasm`): it runs the cases of
// `cases.json` through the module, as the page's worker calls it, and fails unless each gives
// the outcome the same code gives natively (the crate's tests check those). It needs Node 18 or
// later: `node smoke.mjs path/to/qed-learn.wasm`.
import { readFileSync } from "node:fs";
import { isDeepStrictEqual } from "node:util";

const wasm = process.argv[2];
if (!wasm) {
  console.error("usage: node smoke.mjs path/to/qed-learn.wasm");
  process.exit(2);
}
const here = (f) => new URL(f, import.meta.url);
const module = await WebAssembly.compile(readFileSync(wasm));
const imports = WebAssembly.Module.imports(module);
if (imports.length > 0) {
  console.error("the module imports", imports);
  process.exit(1);
}
const { exports } = await WebAssembly.instantiate(module, {});
for (const f of ["memory", "alloc", "free", "file", "judge"]) {
  if (!(f in exports)) {
    console.error(`the module does not export ${f}`);
    process.exit(1);
  }
}
const { memory, alloc, free } = exports;
const encoder = new TextEncoder();
const decoder = new TextDecoder();

// Write bytes into the module's memory, for one call.
function put(bytes) {
  const ptr = alloc(bytes.length) >>> 0;
  if (ptr === 0) throw new Error("the module has no room");
  new Uint8Array(memory.buffer, ptr, bytes.length).set(bytes);
  return [ptr, bytes.length];
}

// Call `f` with these arguments, give them back, and read and give back its result.
function call(f, ...args) {
  const placed = args.map(put);
  // A wasm u64 reaches JavaScript as a signed BigInt.
  const r = BigInt.asUintN(64, f(...placed.flat()));
  for (const [ptr, len] of placed) free(ptr, len);
  const ptr = Number(r >> 32n);
  const len = Number(r & 0xffffffffn);
  const out = decoder.decode(new Uint8Array(memory.buffer, ptr, len));
  free(ptr, len);
  return JSON.parse(out);
}

const fixture = (name) => (name ? readFileSync(here(name)) : new Uint8Array());
const cases = JSON.parse(readFileSync(here("cases.json"), "utf8"));
let failed = 0;
for (const c of cases) {
  const input = encoder.encode(JSON.stringify(c.input));
  const got =
    c.call === "file"
      ? call(exports.file, input)
      : call(exports.judge, input, fixture(c.export), fixture(c.describe));
  if (isDeepStrictEqual(got, c.expect)) {
    console.log(`ok: ${c.name}`);
  } else {
    failed += 1;
    console.error(`FAILED: ${c.name}\n  expected ${JSON.stringify(c.expect)}\n  got      ${JSON.stringify(got)}`);
  }
}
// Many calls leave memory as it was: every argument and result is given back.
const before = memory.buffer.byteLength;
const input = encoder.encode(JSON.stringify(cases[3].input));
for (let i = 0; i < 2000; i++) {
  call(exports.judge, input, fixture(cases[3].export), fixture(cases[3].describe));
}
if (memory.buffer.byteLength > before + (1 << 20)) {
  failed += 1;
  console.error(`FAILED: memory grew from ${before} to ${memory.buffer.byteLength} bytes`);
}
if (failed > 0) process.exit(1);
console.log(`${cases.length} cases ok`);
