
## From fix-experience (round 1, not fixed on this branch)

- UX-10: code is set with JetBrains Mono's ligatures (`=>` drawn as one arrow); `pre.wrapcode` falls
  back to the generic monospace. Fix: `font-variant-ligatures: none` on code, `var(--mono)` there.
- UX-12: a failed build's reason is the last log line ("error: build failed"), and the step id
  `build:project` is shown raw.
- UX-13: "Run a witness" beside the run page's h2, "PEM" on /log and the module link on a theorem
  page are under 24 px next to other targets (WCAG 2.5.8).
- UX-14: the theorem h1's accessible name has spaces from `<wbr>` (`Demo. uses_ axiom`).
- UX-16: a pair from a repository gets `<repository>` and `<proof file>` placeholders and
  `lake exe cache get` without Mathlib; raw ISO times in a step's "Started" and a witness's
  "Posted"; /search with no query shows only the form; the unknown-namespace 404 promises names
  and lists none.
- UX-17: preview images cut long names mid-word without an ellipsis.
- UX-18: the commit field's browser message is "Please match the requested format."
- AGT-11, second half: an invalid repository submission still counts against the 20 an hour.
  A pair is now refused before it counts.
- AGT-13: `/api/v1/version` says `0.1.0` and no commit where `initialize` and `/server.json`
  give the build version.
- SEO-7: "Source code" and the Organization `sameAs` link the private repository. The witness
  key form (`/witness`, the `unknown_witness` error) also points into it, so outsiders cannot
  reach the form until the repository is public or `QED_REPO_URL` names a public place.
- SEO-8: the conditional status line reads "conditional on <date>".
- SEO-10: another registry is named in ADR 0001 and in `prototype/`.
- SEO-11: About now explains the declined mark; AGENTS.md "Brand" still defines three states.
- SEO-13: plain-text 503 bodies ("database unavailable") give no next step.
- SEO-14: docs/seo.md says a feed id includes the run and a theorem stays in its sitemap file.
- SEO-15: the plain-text citation leaves out the DOI; only BibTeX exists.
- SEO-17: "1 verified theorems", the conditional description without a period, "1 more
  constants", JSON-LD nulls, the Submissions source renamed by `submit-project`.
- SEO-18: About does not mention model reviews.
- COR-17, rest: AGENTS.md says "compile-time checked queries". `/api/v1/version` is in the
  OpenAPI document now (`9b23df1`).

## From the engine branch (`integration`, round 1, not fixed)

- SEC-04: the Rekor inclusion proof is checked against the root in Rekor's own answer; neither the
  checkpoint's signature nor the SET is verified (`crates/qed-core/src/rekor.rs:91-148`).
- COR-15: a counted kernel without `family` becomes a family of its own, and nothing requires an
  `own` kernel (`env.rs`, `listing.rs:55`); the production `env-*.json` profiles are not in the
  repository, so no test covers them.
- COR-16: `normalise_commit` accepts 64-digit commits, but `fetch:source` takes the checked-out
  commit from a 40-character line, so such a submission faults five times.
- COR-17, rest: AGENTS.md:95 still says "sqlx with compile-time checked queries" (needs the code or
  an ADR). The architecture claims about every kernel and the comparator are corrected on this
  branch, and so is COR-14 (docs/verification.md: what three steps read from their logs, nanoda and
  lean4lean exits, `QED_PISA_URL`).
- New, statement text: QED's printer knows core notation only. A statement that uses library
  notation shows the constants' names (`Finset.sum s f`, `HasSum f a`). Implicit arguments are
  elided by the binder info of the head constant's exported type, and the exporter shares
  expressions up to `Expr.eqv`, which ignores binder info, so an argument can be shown or elided
  differently from Lean in rare cases. Names that Lean would print with `«»` are stored as the
  export parser writes them (`crates/qed-verify/src/export.rs`, `name_from_parts`), which matches
  Lean for the 27 fixtures but is not Lean's own escaping.
- New, advisory kernel marks are drawn at `opacity: .4` (`web/static/site.css` `.k.adv`, and 0.35 in
  preview images). Their contrast against the page has not been measured against WCAG 1.4.11.
- New, the sandbox tests in `crates/qed-verify/src/local.rs` (read-only world, no network, the fetch
  network) skip when bubblewrap or slirp4netns is missing, which is the case on the CI runner, so CI
  does not run them. They ran here.
- New, a local fetch step reaches every address the host reaches except its loopback, cloud
  metadata (169.254.169.254) and the host's private network included. docs/verification.md tells
  witnesses to run on a machine whose network holds nothing a submission should reach; production
  steps are pods with NetworkPolicies.

## From round 2 (experience: people, agents, SEO and copy), on `fix-r2-experience`

Fixed on the branch while in the same code: AGT2-8 (with UX2-2), AGT2-9 (with AGT2-1), SEO2-7,
SEO2-8, the resource description part of AGT2-10, the "1 theorems are listed" of `/llms.txt` and
the project `.md` count in SEO2-11, and the pair placeholders and Mathlib-less `lake exe cache get`
of UX-16. Still open:

- UX2-9: a delisted theorem's page shows no statement, no link to the earlier passing run, and a raw
  reason ("kernel:lean-paranoid: the kernel rejected it (exit 1): "); its project page says "No
  verified theorem here yet", "not recorded to not recorded", and links to itself.
- UX2-10: pair run pages list the run's declaration (`Cat.solution`, `Cat.disproof`) with "no page"
  instead of linking the pair's target theorem.
- UX2-11: the live run header says "8 of 8 steps passed" while steps remain; the total counts only
  steps that started.
- UX2-12: a skipped submission says "No run has finished yet"; a failed one gives no next step; the
  same failed commit sent again returns the old result without saying so.
- AGT2-7: a repository URL in other letter case starts a second candidate and run
  (`submit.rs:85-95` lowercases only the host).
- AGT2-10, rest: `resources/read` for an unlisted theorem points to `search_theorems`, which cannot
  find it (`get_theorem` can); `/t/…/Name.md` of an unlisted theorem returns HTML.
- AGT2-11: `/api.md` lists 7 error codes of 11 (`not_available`, `unknown_witness`, `refused`,
  `duplicate` missing); `DELETE /api/v1/theorems` answers 405 with an empty body.
- AGT2-12: a project's `verified_theorems` counts conditional theorems and has no description.
- SEO2-9: agents are told about "a submitted pair's sources" (`Challenge.lean`, `Solution.lean`),
  which nothing creates now (`openapi.rs:190-191`, `mcp.rs` `get_run_file`, `api.rs` run files,
  `docs/api.md:20`, the `candidate_has_files` branch of the check commands).
- SEO2-10: a project whose only theorem was delisted stays indexable, and reads "0 verified
  theorems" and "not recorded to not recorded".
- SEO2-11, rest: "1 verified theorems" in the project description, JSON-LD and preview card
  (`browse.rs:318`, `og.rs:223`) and `s.md`; `/index.md` "1 theorems are listed"; the feed's
  "Verified, conditional by QED on".
- SEO2-12: definitions print `∀ (n : Nat), Nat` where Lean prints `Nat → Nat` (printer; soundness
  branch owns `pretty.rs`).
- SEO2-13: About and the badge note promise delisting after any later failing run; the engine
  delists only after a failed re-check of the same subject in the same environment.
- SEO2-14: `docs/distribution.md` drafts "six kernels" copy for publication.
- SEO2-15: a pair's API `file` and `line` point at the challenge's `sorry` line, also for a
  disproof (COR2-08 on the soundness branch covers the declaration's module and line; the page's
  "Proof source" now names the proof file).
- SEC2-05 (soundness branch, not fixed): `analysis::list` checks the module a describe line claims,
  not the module the declaration is in; a hostile describe file could list a dependency's constant
  under an own module. Fix: have qed-export write each own constant's module in its export output
  and refuse a line whose name is not an own constant of that module (needs both exporters rebuilt).
- COR2-09 (soundness branch, doc corrected only): the worker never reads `lean-toolchain`, so
  ingest candidates and `submit-project` without `--environment` are skipped unless
  `QED_DEFAULT_ENVIRONMENT` is set. docs/verification.md now says so. Fix: move qed-web's
  `toolchain.rs` reader to a crate the worker uses (and give the worker that egress), or read
  `git cat-file` for local repositories.
- COR2-10, rest: ADR 0003:22 and AGENTS.md "Architecture" still say the trusted side reads only
  exports, exit codes and hashes (it also reads the describe lines, three step logs and, since
  round 2, directory listings); docs/architecture.md:18 ("listed when its latest verification
  passed") and :63 ("ingest adapters on schedules"); docs/integration.md:389 (the end-to-end pair
  through the worker was repeated in round 1).
- UX2-7, rest: the API and MCP give `nonstandard_axioms` by name only; the page shows each one's
  statement and meaning (`read::axiom_meaning`). Add them to `TheoremRecord`.
- Printer: field notation (`l.length`) is not used, so `List.length l` reads differently from
  Lean's `#check`; coercions name their target, `(↑n : Int)`, where Lean writes `↑n`. Both keep the
  text readable back as the same term; docs/verification.md says so.

## From round 3 (soundness and data), on `fix-r3-soundness`

- COR3-04, rest: a bare `[]`, or another polymorphic constant whose type nothing in the text fixes,
  is printed without that type, as Lean prints it. Lean cannot read it back: `[] = []` gives "don't
  know how to synthesize implicit argument `α`" (the review's `nil_eq`). It never reads back as
  another proposition. docs/verification.md says so. Fix: print `([] : List T)` where no neighbour
  fixes `T`.
- UX3-3, rest: "Already proved?" answers "Probably" for a match that rests on a nonstandard axiom
  without saying so in the answer (`api.rs` answer text); only the row's tag says it. The theorem
  page part is fixed on this branch.
- UX3-3, what is left: a source's own tactic that adds `T._native.native_decide.ax_…` while `T`
  elaborates, with a statement `Decidable.decide p = Bool.true`, still gets the `native_decide`
  explanation. The axiom then states what a `native_decide` axiom states. No compiler evidence
  survives in the module to tell the two apart.
- COR2-10, round 3: the trusted side also reads the exit code of `qed-modcheck` and the commit
  ancestry `fetch:source` lists (it only orders runs). docs/verification.md says so; ADR 0003:22 and
  AGENTS.md "Architecture" still say only exports, exit codes and hashes.

## From round 3 (experience), on `fix-r3-experience`

Fixed on the branch while in the same code: SEO3-5 and UX3-5 (the site's own answer words, with
the lookup), AGT3-3 and UX3-6 (no kernel verdicts for an unsealed run; the breadcrumb after the
live swap), AGT3-5 and AGT3-6 (with the lookup), AGT3-7 (docs/mcp.md examples now run in
`tests/openapi.rs`), SEO3-7, SEO3-8, UX3-7, and the answer half of UX3-3: the lookup's answer now
says when a candidate is conditional ("rests on an axiom beyond the standard three"). Still open:

- SEO3-6: a `def … : Prop` pair is shown as `theorem QED.Statement.main : …`, the definition by its
  value, with no line saying so; the text cannot be pasted next to the definition. Fix: show
  `def QED.Statement.main : Prop := …`, or one line saying the target is a definition of a
  proposition shown by its value (`render::record_statement`; the printer side is the soundness
  branch's).
- AGT3-4: after a module-check fault (ADR 0005 scan) no step failed: `fetch:source` is `passed`
  and the reason names it; `get_step_log` shows only git. Fix: mark the named step `fault`, or add
  a step for the scan, or have the skill say to read `reason` first.
- AGT3-8: an incomplete theorem QED never listed has `last_verified_at` (the date of the run that
  checked it), while the field is described as "When a run last listed it". Fix: null for a theorem
  never listed, or describe it as the last run that checked it.
- UX3-2, rest: a coercion that Lean infers and the text does not write still misses:
  `theorem t (n : ℕ) : -(n : ℤ) + n = 0` finds nothing, while `-↑n + ↑n = 0` and
  `-(n : ℤ) + (n : ℤ) = 0` find `-(↑n : Int) + (↑n : Int) = 0`. Field notation on a bracketed term
  resolves only when the term starts with a bound variable of known type, a list literal or a
  tuple, and chained fields keep the first field's namespace (`(l ++ m).length.succ` reads as
  `List.succ`). Both are misses, never false matches.
