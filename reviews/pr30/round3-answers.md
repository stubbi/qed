# Round 3: what the fixers changed, and what they left open

Copied by the lead from the two fixers' reports. Reviewers check each claim against the code.

## Branches

- **Soundness and data:** `fix-r3-soundness`, at `dc4b45b`, based on `b1165bc`.
- **Experience:** `fix-r3-experience`, at `69e5e40` before it merged the soundness branch.
- **`integration` (PR #30):** moves to the combined head before round 4. That head's checks are in docs/integration.md, under "Combined round 3 head".

## Soundness and data

- **SEC3-01 and SEC3-02 (Critical).**
  - The attacks are rebuilt as corpus entries `n18_constants_swapped` and `n19_name_twice` (`12c6e8c`). Both passed on v4.33.1 before the fix.
  - The fix (`0a7ac93`, `8f772f0`) is a new QED-built tool, `qed-modcheck` (`deploy/lean/qed-export/QedModcheck.lean`). It runs as a counted step, `check:modules`, after the build and before the export, wherever counted kernels read modules. It refuses a module whose names and constants differ in count, disagree on a name, or repeat a name.
  - `qed-export` makes the same check on the modules it exports, as a second line.
  - A new kernel input, `fresh`, replays the whole import closure through a generated root module `QedRoot`; no run module may use that name.
  - The core v4.33.1 environment uses `fresh` for both counted kernels. Measured cost per kernel: 65 to 94 s of CPU importing only `Init`, and 124 s and 178 s of CPU importing `Lean`.
  - The Mathlib environment keeps module replay plus the module check, because `fresh` was not measured with Mathlib.
  - ADR 0005 has new decisions 5 and 6, and its wrong claims are corrected, as in docs/verification.md (`3363190`).
  - Two more variants were tried and did not pass: the duplicate in reverse order, and lists of different length.
  - Corpus results, 61 of 61 in each setup:
    - v4.36.0: 5 min. `n18` and `n19` fault at `export:project`.
    - v4.33.1 with module replay: 3 min 44 s. `n18` and `n19` fail at `check:modules`.
    - v4.33.1 with `fresh`: 21 min.
- **COR3-01 / UX3-4** (`e4ad067`): a run in another environment changes neither the candidate's state nor the listing. The daily sample re-checks a candidate in its listing's environment.
- **COR3-03** (`e49fedf`): `fetch:source` lists the commit's ancestors (`git rev-list`). A theorem moves only to a run of a descendant commit.
- **COR3-02** (`f59e898`): the printer writes `_root_.` where a variable would capture a constant.
- **COR3-04 and the printer part of UX3-1** (`1dc19e3`): non-Nat numerals show their type, as in `(1 : Fin 1)`, and every `∃` variable shows its type. There are 7 new fixtures, and 57 statements read back as the same term on both toolchains.
- **AGT3-2** (`b1c996c`): a fault that will be retried reports `finished: false`, with `poll_after_seconds` set to when the next attempt is due.
- **UX3-3** (`c0008a2`): the native_decide explanation applies only to an axiom that meets all three conditions:
  - its statement is `Decidable.decide p = Bool.true`;
  - the theorem that uses it is its parent;
  - its source line is at or after the parent's line.

  The fixer found that the round 3 premise was wrong: Lean 4.36's real axiom does have a source line. Any other declared axiom reads "The run's source declares this axiom."
- **SEO3-2, SEO3-9 and SEC3-04** (`1993d26`): About, the submit page, the skill, architecture.md, operations.md and deploy/README.md describe what QED trusts and what a repository must not hold.
- **AGT3-4 (Low)** (`cad7523`): a step changed after it finished is sent again before the seal.
- **Checks at dc4b45b:**
  - fmt and clippy: clean;
  - workspace tests: 407 pass, 0 fail;
  - statements: 57 read back on both toolchains;
  - the corpus as above.

## Experience

| Finding | Commit | What changed |
| --- | --- | --- |
| SEC3-03 (High) | `7838bfa` | Text nested deeper than 400 levels is refused before the parser recurses. The parser no longer copies tokens at each level, and it handles leading `¬` in a loop. The test uses 20,000-character inputs on a 2 MiB thread. |
| SEO3-1, AGT3-1, UX3-1 (Highs), AGT3-5, AGT3-6, SEO3-5, UX3-5 | `abfcf09` | The shape keeps the types of `∀`, `∃` and `fun` binders and the brackets of premises. Migration 0107 adds shapes without binder types; for a negation, a type the stored text leaves out never counts. Only a hash match is exact. Text matches are candidates under `similar` and `negations`, on the site, REST, MCP, the skill and the docs. A test refuses "Probably", "same statement", "disproved", "does not hold as written" and "do not try to prove" on every surface. |
| UX3-2 | `d6eb5c9` | The lookup reads Lean's `#check` forms. |
| UX3-7 | `84ca328` | Redundant brackets are dropped, and `/\` and `\/` are read. `shapes::VERSION` is 4. |
| SEO3-3 | `de5704b` | Lists show "Disproof of X" with status and date. A pair is no longer related to other pairs through `QedSubmission`. |
| SEO3-4 | `b7cdc30` | The docstring is removed from the JSON-LD. |
| AGT3-3, UX3-6 | `ebb828f` | A run that is not sealed has empty `kernels` and no kernel strip. The live swap replaces the breadcrumb. |
| SEO3-7 | `590ce58` | "(from the author's docstring)". |
| SEO3-8 | `f497dc5` | Wording slips. |
| AGT3-7 | `5169c2a` | The docs/mcp.md examples are re-run and tested. |

The experience fixer also changed the answer part of UX3-3: the answer now says when a candidate is conditional.

Checks at `5169c2a`:
- fmt and clippy: clean;
- workspace tests: 410 pass, 0 fail;
- pipeline tests: 88 pass;
- `check_site.py --quick`: 0 problems in 32 page types × 2 widths × 2 themes.

Known: commit `abfcf09` has an unscoped subject (`fix: …`). Rewording it would need a force-push, so it stays as it is.

## Left open, as Low or known

- **Lows:** in lows.md, "From round 3" (soundness) and "From round 3 (experience)":
  - SEO3-6, AGT3-4 (the rest), AGT3-8;
  - the untyped `[]`;
  - a coercion Lean infers but the text does not write;
  - COR2-10 for round 3.
- **Production environment files:** any environment whose counted kernels read modules must name `module_check` (`/opt/qed-export/<toolchain>/bin/qed-modcheck`). The core v4.33.1 environment uses `"input": "fresh"` with `--fresh {root}`. The environment files ship in the verify image (follow-up PR #34), which must adopt this.
