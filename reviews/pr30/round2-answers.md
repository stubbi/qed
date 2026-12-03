# Round 2: what the fixers changed, and what they left open

Copied by the lead from the two fixers' reports. Reviewers check each claim against the code.

## Branches

- Soundness: `fix-r2-soundness`. The code is final at `689959b`; `dc108f9` adds docs only. It is merged into the experience branch.
- Experience: `fix-r2-experience`. It merges the soundness branch. Its head before that final merge was `506ac9d`.
- `integration` (PR #30) moves to the combined head before round 3.

## Soundness (SEC2, COR2 and the printer)

### SEC2-01 and SEC2-02 (Critical)

These are fixed by design (`c81ad95`; ADR 0005; docs/verification.md, "What a run may bring"):

1. **No compiled files come in.**
   - After `fetch:source`, a run faults on any of these in the checkout:
     - compiled Lean files: `.olean`, any `.olean.*` part, `.ilean`, `.ir`, `.ir.sig`;
     - Lake traces;
     - native libraries and objects: `.so`, `.dylib`, `.dll`, `.a`, `.o`, `.bc`;
     - a `.lake` or `lake-packages` directory.
   - After `fetch:dependencies`, the same scan runs again over the checkout and every package Lake cloned. Only `.lake/packages` and `.lake/config` are allowed.
   - A package linked from the environment must still be that link.
   - Fetched packages are built from source. The Mathlib cache step is gone.
2. **Module names are unambiguous.**
   - The environment's libraries come first on `LEAN_PATH`.
   - A run faults when a module root is `Init`, `Std`, `Lean`, `Lake`, a declared environment root, or a top-level module name of an environment library.
   - A run also faults when two of its libraries share a root. Pairs use the same set of roots.
   - A package that the environment has at another revision is refused before anything is fetched.
3. **One part per module.** Where counted kernels replay modules, a module in parts faults the run (`.olean.server`, `.olean.private`, `.ir`, `.ir.sig`). Lake's `.olean.hash` files are allowed.

### Whole-environment replay on v4.33.1

Considered and not adopted:
- Neither counted kernel on v4.33.1 reads an export.
- `--fresh` works, but it replays the whole import closure in every run: 65 to 94 s CPU for `Init` alone.
- ADR 0005 records `--fresh` as the path where it fits.

### Attack corpus

- `n12` to `n15` were added. Before the fix, all four were listed on v4.33.1. Now each faults; `n14` fails at the kernel on v4.36.0.
- The corpus passes 59 of 59 on v4.33.1 and on v4.36.0.
- These variants were tried and did not beat the design:
  - `-Ddebug.skipKernelTC` with `addDecl`: fail;
  - a committed `.so` with `--load-dynlib`: fault.
- `precompileModules`, plugins and lakefile environment variables were reasoned about, not run.

### Other fixes, one commit each

| Commit | Findings | What changed |
| --- | --- | --- |
| `54ab6bc` | COR2-01, SEC2-04, UX2-6, COR2-03, COR2-08 | The statement printer. Arrows keep their parentheses. A hidden instance that mentions a constant the run declared is printed with `@`. It now prints if-then-else, dependent if, tuples, list literals, coercions as `(↑n : Int)`, and applied `∘`. A `def … : Prop` target is shown by its value. A disproof names the solution's module. There are 50 fixtures, each read back by Lean on both toolchains. |
| `c5d3047` | UX2-7 | `native_decide` axioms get rows: each extra axiom's statement and what it means. |
| `b12985e` | SEC2-03 | The DOI fallback takes only runs of the theorem's own project, and never a declaration that uses `sorryAx`. |
| `8fdaeb3` | SEO2-6, AGT2-3, COR2-05, UX2-8 | A taken-back theorem shows the failing run's verdicts. `last_verified_at` is documented as the last pass. |
| `7db21a2` | COR2-02 | A theorem never moves back to an older candidate's run. |
| `9ab984a` | COR2-06 | A run in another environment does not change the listing or the candidate's state. |
| `94bbeda` | COR2-04 | When the last lease runs out, the candidate ends `fault`. |
| `689959b` | SEC2-06, COR2-11 | The dev database socket moved to `/tmp/qed-dev-db-<uid>`, with TCP still refused. The worker's test accepts a database URL that has a query. |

### Checks at `689959b`

- fmt and clippy (`-D warnings`): clean.
- `cargo test --workspace`: 383 pass, 0 fail.
- `tests/statements.rs`: passes on both toolchains.
- Pipeline script tests: 88 pass. `shellcheck` is clean.
- `cargo deny` was not run; no dependency changed.

## Experience (UX2, SEO2, AGT2)

| Commit | Findings | What changed |
| --- | --- | --- |
| `53f678e` | UX2-1 (fixtures) | `qed-seed` stores statements as the engine prints them. |
| `d2b9ad8` | AGT2-1, SEO2-2, UX2-1, AGT2-6, AGT2-9, COR2-12 | "Already proved?" matches by shape. Migration `0106_web_statement_shapes.sql` adds a `statement_shapes` table with MD5 indexes, filled through a trigger queue. qed-web computes queued shapes, up to 500 before each lookup. A new `disproved` list (match `negation`) appears on the site, REST and MCP. A hash miss says "QED lists no verified theorem with this hash." |
| `08da384` | AGT2-2, SEO2-1, SEO2-3, SEO2-4 | Disproofs and conditional results are named as such on every surface. A `summary` field was added. `polarity` is explained in the skill, MCP, schemas and docs. |
| `3a1ce60` | AGT2-4 | `check_lean` and search by meaning are offered only when a checker is configured. |
| `af5c9fb` | AGT2-5 | A running run can be followed over REST and MCP (`running`, `result: running`, `sealed: false`, `poll_after_seconds`). |
| `e91f163` | SEO2-5 | The pair refusal and the submit advice say that a repository is checked as a project, with no challenge compared. |
| `4c817ad` | UX2-2, SEO2-7, COR2-07, AGT2-8 | v4.33.1 keeps 7 kernel verdicts and counts 5 advisory kernels. |
| `4359557` | UX2-3, SEO2-8 | Advisory marks are drawn at full colour: lowest contrast 5.41:1 light, 6.78:1 dark. Their key is explained. `tests/contrast.rs` was added. |
| `84678a8` | UX2-4 | A pair's repository, commit and proof file come from the attestation. |
| `899fecf` | UX2-5 | `environment.json` lists each kernel and comparator as the attestation records it. |
| `fa8f929` | | `check_site.py` gains two page types: the disproof page and "Already proved?" on a refuted statement. |

Checks at `fed0bad`, which merges `c5d3047`:
- fmt and clippy: clean.
- qed-web and qed-core tests: 176 pass, 0 fail.
- `check_site.py --quick`: 0 problems in 32 page types × 2 widths × 2 themes.
- axe: 0 violations.

## Left open, answered as Low or as a known item

- **SEC2-05 (Low):** needs both exporters rebuilt. It is in `lows.md`.
- **COR2-09 (Low):** the doc is corrected. The worker still does not read `lean-toolchain`. It is in `lows.md`.
- **COR2-10:** the rest of it is in `lows.md`.
- **Not yet in the API and MCP:** the axiom statements.
- **Printer departures from Lean:** no field notation, and coercions show their target.
- **The Mathlib environment `v4.33.1-mathlib-0df444a3`:** it was built with Mathlib's cache and must be rebuilt from source before it serves runs. This is a release step, tracked in docs/integration.md.
- **Cost of the new rules, by design:**
  - a project that fetches Mathlib at a revision no environment has hits the step time limit;
  - projects that commit `.lake`, or use the module system on v4.33.1, fault with a reason.
- **The other Lows:**
  - AGT2-7, AGT2-10 (rest), AGT2-11, AGT2-12;
  - UX2-9 to UX2-12;
  - SEO2-9 to SEO2-15;
  - SEO2-15 / COR2-08: the API `file` and `line` of a pair.
  All are in `lows.md`.
- **A note from the experience fixer:** qed-web writes `statement_shapes`. A call from `db::record` would fill shapes at record time too. It was not made, because that code belongs to the soundness side.
