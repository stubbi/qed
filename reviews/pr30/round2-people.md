# Round 2, people in a browser: stubbi/qed PR #30 at bcc6ea0

Reviewer: a fresh agent. Lens: people in a browser. Prefix: UX2. Date: 3 Dec 2026.

Head: I ran `git fetch origin` at the start and again at the end. `origin/integration` was `bcc6ea0baacb` both times.

Verdict: not clean. There is 1 High, 7 Medium and 4 Low findings.

## Method

- **Build.** I built `qed-web`, `qed-worker` and `qed-verify` once in the shared target, with `--locked`, and hard-linked them into `/tmp/ux2-pr30/bin`.
- **Database.** Postgres 16 on a Unix socket only, at `/tmp/ux2-pr30/pg`, port 55488. It held two databases:
  - `e2e`, filled by the engine;
  - `seed`, filled by `qed-seed --reset`.
- **Site.** qed-web served `e2e` on port 8488 and `seed` on port 8487.
- **Seeding through the engine.** I followed `docs/integration.md`:
  - `qed-worker migrate`;
  - `submit-project --local --environment v4.36.0-core` for:
    - the demo project;
    - a private copy (`hidden`);
    - an edge project I wrote: a 199-character name in an 8-level namespace, `Edge.«théorème de l'addition»`, `Edge.Poincaré`, Greek names, a long axiom, `native_decide`, `if`, `∘`, tuples, list literals, instance binders and coercions;
    - a project that does not build;
    - a `recheck` project;
  - `ingest-catalogue` for a 3-problem catalogue I wrote (a proof, a disproof and a membership statement) on v4.36.0, and once more on v4.33.1;
  - `drain` with the local executor, then `sign-head` and `verify-log`.
- **The delisted theorem.** I re-checked `recheck` in the same environment id, with `lean-paranoid` replaced by a command that exits 1 (`envs-bad`). Its theorems became `failed`.
- **Submissions.** I made submission rows for the local candidates. I also sent real submissions through the form:
  - mathlib4 at the `v4.36.0` tag: supported;
  - mathlib4 at master, which asks for `v4.37.0-rc1`: unsupported;
  - the same commit twice: a resubmission.

  I held the accepted Mathlib job back, so nothing was downloaded.
- **Browser.** Chrome headless through Playwright, at 390 px (mobile, touch) and 1280 px, in light and dark, on 48 routes. I ran axe-core 4.10.3 (WCAG 2/2.1/2.2 A and AA plus best practice) on every route in both themes.
- **Further passes:**
  - Tab walks;
  - `Accessibility.getFullAXTree`;
  - a live run followed in a 390 px page;
  - Slow 3G and 3G with 4x CPU;
  - the commands on the theorem and log pages, run as written;
  - a witness run (`qed-verify witness run`) posted before and after registering its key.
- **Repository checker.** `tests/e2e/check_site.py --quick` against the seed: "0 problems in 30 page types x 2 widths x 2 themes". It reads `qed-seed` fixtures only, and their statement text has a different form from the engine's (see UX2-1). So it cannot see UX2-1 or UX2-6.

## Round 1 findings at this head

| Round 1 | Now |
| --- | --- |
| UX-1 notation, "Already proved?" | **Half fixed.** Statements now read in notation (`∀ (a b : Nat), a + b = b + a`, `∃ n, n > 5`, `x ∈ l ++ m`). "Already proved?" still answers "No match" for the round 1 inputs (UX2-1). Some core notation is still missing (UX2-6) |
| UX-2 pair statements | **Fixed.** `/t/corpus/Cat.S_members.main` shows `theorem Cat.S_members.main : ∀ (l m : List Nat) (x : Nat), x ∈ l → x ∈ l ++ m`. The disproof shows `¬∀ (n : Nat), n = 0` under "Disproof of …" |
| UX-3 live run | **Fixed.** See "UX-3 in detail" below |
| UX-4 word search | **Fixed.** `q=commutative`, `Addition`, `reversed`, `Doubling`, `adds`, `membership` and `théorème` all find their theorems |
| UX-5 long names at 390 px | **Fixed.** No route is wider than the viewport at 390 or 1280 px. This includes the 199-character theorem and the long `?ns=` heading |
| UX-6 queue position | **Fixed.** "It is number 1 in the queue." The API has `queue_position: 5` |
| UX-7 checked, not listed | **Fixed.** "Checked, not listed" lists `Edge.todo` with "incomplete: The proof uses sorry." |
| UX-8 witness flow | **Fixed in the flow.** The run page offers `spec.json` and `environment.json`, and `/witness` and `unknown_witness` name the form. The witness run was refused, then registered, then compared ("agree", 36 hashes). The form is in the private repository, which is the known SEO-7. New: `environment.json` is not the run's environment (UX2-5) |
| UX-9 escaped and Unicode names | **Fixed.** `Edge.«théorème de l'addition»`, `Edge.Poincaré` and `Edge.ε_lt_δ₁_even` are listed. Their Check.lean lines run in Lean 4.36.0 |
| UX-11 log key | **Fixed.** The /log commands, run as written: "Signature Verified Successfully" and "every entry hash matches" |
| UX-10, 12, 13, 14, 16, 17, 18 | Still hold, as `lows.md` records. Not raised again. UX2-4 adds new evidence to UX-16 |

### UX-3 in detail

I followed submission `55e4cf53` at 390 px (log `follow-edge.out`):
- 01:07:48: "1 of 2 steps passed".
- Steps 3 to 10 were added as each one started.
- 01:11:24: "The run has finished. Loading its result."
- In the same second the page became `/v/1262ae81…` with "11 of 11 steps passed". The live region said "The run has finished: Passed." Focus stayed on `SUMMARY#step-1`.

The old run address answers 303 to the verification. Without JavaScript the page says "Reload the page to see how far it has got." UX2-11 has one remaining Low here.

## High

**UX2-1. "Already proved?" still answers "No match" for statements QED verified, written as people write them. This is the second half of UX-1 and it is not fixed.**

Where: `crates/qed-core/src/read/search.rs:526-583` (`find_statement`), `/search?mode=statement`, `POST /api/v1/statements/find`.

What is wrong: the engine now stores each statement in Lean's printed form, `∀ (a b : Nat), a + b = b + a`. The exact-text path compares the input's text after the colon with that string. The shape path does handle binders, but it only finds candidates through words of 3 or more letters (`statement::words`). A statement made of bound variables, `Nat` (which becomes `ℕ`), numerals and operators has no such words, and the unit test asserts so (`search.rs:646`). So the pasted form never meets the stored one.

The same round 1 inputs, against engine-verified theorems:

```
theorem t (a b : Nat) : a + b = b + a            No match   (Demo.add_comm' states exactly this)
theorem Demo.add_comm' (a b : Nat) : a + b = b + a := Nat.add_comm a b   No match  (its own source line)
theorem t : ∀ n : Nat, n * 1 = n                 No match   (Demo.mul_one')
theorem x (p : Prop) : p ∨ ¬p                    No match   (Demo.em')
theorem t : ∃ n : Nat, n > 5                     No match   (Demo.uses_axiom)
(n : ℕ) : n + 0 = n                              No match   (Cat.S_good.main: ∀ (n : Nat), n + 0 = n)
∀ n : Nat, n + 0 = n                             No match   (the catalogue file's own text)
theorem t (l : List Nat) : l.reverse.reverse = l No match   (stored as List.reverse (List.reverse l) = l)
∀ (a b : Nat), a + b = b + a                     Probably   (only Lean's printed form matches)
```

The page says "The theorem name, the names of bound variables and spellings such as Nat for ℕ do not count." The site's own error text suggests the example `(n : ℕ) : n + 0 = n` (`statement.rs:77`). That example finds nothing (`shots/statement-example-nomatch_390_light.png`).

Why the tests pass: the `qed-seed` fixtures store `type_text` in binder form (`(n : ℕ) : ∃ p, n ≤ p ∧ Nat.Prime p`). The engine stores `∀ (n : Nat), …`. So the site's tests and `check_site.py` never meet engine-format data.

Who is affected: a researcher who checks before spending time is told "No match" for a theorem QED lists word for word.

Smallest fix:
- Compare shapes for exact matches too. Store `statement::shape(type_text)`, or its hash, per declaration and index it. Look up the input's shape directly instead of going only through words.
- Add a test with engine-printed text: `theorem t (a b : Nat) : a + b = b + a` must find `∀ (a b : Nat), a + b = b + a`.

## Medium

**UX2-2. On v4.33.1 pages, one advisory kernel's verdict is dropped and the advisory count is wrong.**

Where: `crates/qed-core/src/read/kernels.rs:117-130` (`find`, "A counted kernel wins over an advisory one of the same kind"); its test at `kernels.rs:270-290`.

What is wrong: the v4.33.1 profile runs 7 kernels: 2 counted and 5 advisory. The Mathlib environment `env-v4.33.1-mathlib` uses this profile too. Its kernels include `lean-4.33.1` (counted) and `lean-default-4.36` (advisory). Both map to the "Lean default" slot, and the advisory one is thrown away. Evidence:
- Run `/v/1e8e559b…` lists steps 7 to 13: `lean-4.33.1`, `lean4lean-4.33.1`, `lean-default-4.36`, `lean-paranoid-4.36`, `nanoda-4.36`, `con-leche-4.36` and `con-ron-4.36`.
- Its "Kernel verdicts" show 6. There is no `lean-default-4.36`.
- The theorem page and preview say "2 of 2 counted kernels accepted; 4 advisory kernels also ran." But 5 ran (`shots/advisory-marks_390_light.png`).
- The API agrees with the pages: `kernels_advisory: 4`, and 6 `kernel_verdicts`.
- The unit test feeds 5 advisory kernels and asserts the sentence "4 advisory kernels also ran".
- About says of these kernels: "the page shows their verdicts".

Who is affected: every theorem from the Mathlib environment carries a false count. An advisory rejection by Lean 4.36's own kernel would be invisible.

Smallest fix: keep one entry per kernel run, for example "Lean default (4.33.1)" and "Lean default (4.36, advisory)", instead of one per slot. Count advisory kernels from the run's records. Correct the test.

**UX2-3. Advisory kernel marks are below the 3:1 contrast that WCAG 1.4.11 asks for.**

Where: `web/static/site.css:86` (`.k.adv { opacity: .4; }`).

Evidence: the contrast of the mark colour at opacity 0.4 over `--paper`, computed with the WCAG formula:

| Mark | Light | Dark |
| --- | --- | --- |
| Accepted | #9a9c9c on #f3f4ef = **2.50:1** | #656969 on #0f1318 = **3.35:1** |
| Declined or not run | **1.77:1** | **2.08:1** |

Chrome confirms `opacity: 0.4` with `background rgb(20,25,32)` on the advisory marks (`shots/advisory-marks_390_light.png`, `…_dark.png`).

Why it matters: on list rows (home, search, project) the strip is the only visual sign of the kernels. `lows.md` records this as "not measured". It is now measured, and it fails AGENTS.md "Accessibility: WCAG 2.2 AA".

Smallest fix: mark advisory kernels with a shape or pattern at full contrast, such as a dashed or inset border, instead of opacity. Add the advisory colours to the contrast checks.

**UX2-4. Catalogue pairs lose their commit, their proof file and their reproduction commands. This breaks the AGENTS.md rule "every entry links its repository, commit and licence".**

Where:
- `crates/qed-core/src/read/theorems.rs:353-376` and `402-404`. The site reads `c.payload->'upstream'` and `c.payload ? 'files'`.
- The engine's catalogue ingest writes `payload.spec.origin = {repo, commit}` and the `provenance` row (`crates/qed-worker/src/ingest/catalogue.rs:402-421`).

The data is there. For candidate `members` the payload holds `"origin": {"repo": "https://github.com/example/catalogue", "commit": "c1c9519b…"}` and `"solution": {"path": "proofs/members.lean"}`. The site never reads it.

Evidence on `/t/corpus/Cat.S_members.main` and `/t/corpus/Cat.S_zero.main`:
- "Project and credit" has a Repository row and no Commit row.
- The API returns `"commit": null`.
- The BibTeX reads `howpublished = {…, challenge and solution files, commit }`, and the plain-text citation reads "(challenge and solution files, commit )".
- "Check it yourself" reads `git clone --filter=blob:none '<repository>' && cd '<repository>'`, `git checkout '<commit>'`, `lake exe cache get` and `lake env lean '<proof file>'` (`shots/pair-placeholders_390_light.png`).
- "Proof source" says `CatStatements/S_zero.lean, line 2.` That path does not exist. The statement is in `statements/zero.lean`, and the proof in `proofs/zero.lean`.

Who is affected: every pair from a catalogue. A mathematician who cites one gets a citation without a commit.

Relation to earlier findings: this widens UX-16, a Low that covered the placeholders only, with the root cause and the rule it breaks.

Smallest fix: read the commit and the solution path from `payload->'spec'->'origin'` and `payload->'spec'->'solution'->>'path'` (or from `provenance`). Name the proof file in "Proof source". Add a test that ingests a catalogue through the engine and checks the theorem page.

**UX2-5. A run's `environment.json` describes the environment as it is registered now, not as the run used it.**

Where:
- `crates/qed-web/src/api.rs:1143-1157` (`environment_of`). It replaces the attested environment's kernels with `v.env_kernels`.
- `crates/qed-core/src/read/verifications.rs:54,89` read `e.kernels`.
- `upsert_environment` (`crates/qed-core/src/db/registry.rs:163-180`) overwrites `kernels` each time a worker starts.

Evidence, after a worker started with a changed `v4.36.0-core`:
- `/api/v1/verifications/44ff154f…/files/environment.json` gives `lean-paranoid` argv `["/bin/sh","-c","echo … exit 1","{export}"]`. A copy is kept at `shots/env-served-for-run-44ff154f.json`. That run's attestation records `…/bin/leanchecker-paranoid --silent --from-export …` with `binary_sha256 cd9a6ddb…`.
- After the good environment was registered again, the reverse holds. Run `dd695c86`'s `environment.json` says `leanchecker-paranoid`, while its attestation says `/bin/sh -c …`.

The run page calls the file "The environment the run used". Environment ids such as `v4.36.0-core` do not change when a kernel is upgraded. So after any kernel change, a witness who follows the site repeats the run with other kernels.

Smallest fix: build `environment.json`'s kernels from the run's own attested steps (`command`, `outputs.version`, `outputs.binary_sha256`), not from `environments`.

**UX2-6. Several core notations still print as constant applications, so the "Lean statement" differs from what Lean prints.**

Where: `crates/qed-verify/src/pretty.rs`. The `INFIX` table needs exact arity (`args.len() == arity`, line 239). There is no case for `ite`, `dite`, `Prod.mk`, list literals or coercions.

Evidence: stored `type_text`, compared with `lake env lean` `#check` on the same project:

```
Edge.ite_fun    QED:  (fun k => ite (k = 0) 1 k) (n + 1) = n + 1
                Lean: (fun k => if k = 0 then 1 else k) (n + 1) = n + 1
Edge.comp_pair  QED:  Function.comp f g x = f (g x) ∧ Prod.fst (Prod.mk x (f x)) = x
                Lean: (f ∘ g) x = f (g x) ∧ (x, f x).fst = x
Edge.length_lit QED:  List.length (1 :: 2 :: 3 :: []) = 3 ∧ String.length "abc" = 3
                Lean: [1, 2, 3].length = 3 ∧ "abc".length = 3
Edge.int_neg    QED:  -Nat.cast n + Nat.cast n = 0        Lean: -↑n + ↑n = 0
Edge.fin_lt     QED:  Fin.val i < n + 1 ∧ …               Lean: ↑i < n + 1 ∧ …
```

`shots/statement-ite_390_light.png` shows the first case.

Why this is more than the known Low: `lows.md` says the printer "knows core notation only" and that library notation shows as names. `if … then … else`, `(a, b)`, `[a, b]` and applied `∘` are core (Init). The integration doc's claim "QED prints statements from the export with core notation" is therefore true only in part. These statements also fall into UX2-1.

Smallest fix: print `ite`/`dite` as `if … then … else`, `Prod.mk` as `(a, b)`, `cons … nil` chains as list literals, and over-applied infix heads with parentheses. Add these to `tests/fixtures/statements/Stmt.lean`.

**UX2-7. A theorem built with `native_decide` is "conditional on" an axiom that the page neither shows nor explains.**

Where: `/t/local-edge-…/Edge.native`.

Evidence:
- The page says "Verified by QED, conditional on 3 Dec 2026. It rests on 1 axiom beyond the standard three."
- The Axioms box reads: "This theorem rests on Edge.native._native.native_decide.ax_1_1 … Whether they are true is not something a kernel can check."
- "Definitions it uses" is missing. The auxiliary axiom is not a recorded declaration: `select … from declarations where name like '%native%'` returns `Edge.native` only. For `Demo.uses_axiom` the page does show `axiom Demo.big : ∃ n, n > 10`.
- About explains the case as "con-leche and con-ron decline Lean.ofReduceBool". On Lean 4.36 that name never appears; `#print axioms` gives `[Edge.native._native.native_decide.ax_1_1]`.
- Screenshot: `shots/native-axiom_390_light.png`.

Who is affected: a mathematician cannot tell from the page what the condition is: that the result trusts Lean's compiler to evaluate a decision procedure. `native_decide` is common in competition and computer-science proofs.

Smallest fix:
- Recognise `…._native.native_decide.ax_*` and `Lean.ofReduceBool` axioms. Say in one sentence that the proof trusts code compiled and run by Lean's compiler.
- Show the axiom's statement from the export.
- Update About for 4.36 names.

**UX2-8. The API record of a delisted theorem says that every kernel accepted. This is outside my lens; I found it while doing task 3.**

Where: `crates/qed-core/src/read/theorems.rs:389-391`. `jsonb_build_object('run', v.kernels, 'declaration', d.kernels)` takes `v` from the failed run and `d` from the passing run's declaration. Delisting moves `latest_verification_id` only.

Evidence: `GET /api/v1/theorems/local-recheck-…/Recheck.zero_add'` returns:
- `"status": "failed"`;
- `"verification": {"result": "fail", …}`;
- `"kernels_accepted": 6, "kernels": 6`;
- every `kernel_verdicts[]` entry `"verdict": "accepted"`, including "Lean paranoid".

The run it names (`/v/dd695c86…`) shows Lean paranoid "rejected", and four kernels "not run".

Smallest fix: when the latest verification is not the declaration's run, take the verdicts from the run only. Or clear `latest_declaration_id`'s per-kernel verdicts when delisting.

## Low

**UX2-9. What a visitor sees after a failed re-check.**

The theorem page (`shots/theorem-delisted_390_light.jpg`):
- It says clearly that QED no longer lists the theorem.
- It shows no Lean statement and no link to the earlier passing run. A reader who arrives from a citation or a badge cannot confirm which statement was taken back.
- The reason is raw: "kernel:lean-paranoid: the kernel rejected it (exit 1): ". It shows a step id and ends in a colon.

The project page `/p/local-recheck-…`:
- It says "No verified theorem here yet." The theorems were verified and then taken back.
- It says "First and last run: not recorded to not recorded", although two runs are recorded.
- "Show every theorem of recheck" links to the same page.

Fix:
- Show the statement and both runs on the delisted page, with the reason in words.
- On the project page, count theorems that were taken back and say so.

**UX2-10. Pair run pages say the run's declaration has "no page".**

`/v/a619e791…` and `/v/0e32b7b1…` list `Cat.solution` and `Cat.disproof` with "no page". The runs listed `/t/corpus/Cat.S_good.main` and "Disproof of Cat.S_zero.main". A person who goes log entry, then run, cannot reach the theorem.

Fix: link the pair's target theorem from its run page.

**UX2-11. The live run header gives the wrong total while steps remain.**

At 01:09:44 the header read "8 of 8 steps passed", with three steps still to come (`follow-edge.out`). The total counts only steps that have started.

Fix: count from the pipeline's plan, or say "8 steps passed so far".

**UX2-12. Submission pages after a skip or a failure.**

- A skipped submission (`/submit/cfb29f86…`) says "No run has finished yet. This page shows each run as it ends." No run will happen.
- A failed submission explains the failure but not the next step ("fix the project, commit, and submit the new commit").
- Sending the same failed commit again returns the old result without saying that it was checked before.

Fix: give each finished state its own empty text and next step, and show `existing`.

## Passes

- **axe-core.** 0 violations on 48 routes × 390/1280 × light/dark. One `h1` per page. No sideways scroll anywhere.
- **Keyboard.** A 2 px focus ring on every stop, with no traps, on the theorem, run and statement pages. On the submit form, focus moves to the error box. The repository field has `aria-invalid` and `aria-describedby`.
- **Accessibility tree.**
  - The strip names read, for example, "4 of 6 counted kernels accepted. con-leche: declined. con-ron: declined". The table cells carry the same names.
  - The sections are named regions.
  - The `h1` still reads "Demo. uses_ axiom" (UX-14, known).
- **No JavaScript.** Every page reads complete with JavaScript off.
- **Weight and speed.**
  - Brotli HTML: theorem 5.3 kB, home 4.6 kB, run 10–11 kB.
  - Server time: 19–56 ms.
  - Cold first contentful paint: 4.6–4.9 s on Slow 3G and 1.5–1.7 s on 3G at 4x CPU.
  - Total transfer: 125–159 kB, of which about 141 kB are five fonts. This is the same as round 1.
- **Privacy.** The private project, its theorem, its run and its API record answer 404. They are absent from search and `/data/theorems.jsonl`. Log entry 4 says "Private run".
- **Unsupported toolchain.** The form answers 422: "The repository asks for leanprover/lean4:v4.37.0-rc1 … QED checks these toolchains now: … Move the project to one of these toolchains, commit, and submit the new commit."
- **Supported toolchain.** The form answers 303 to "Waiting … number 1 in the queue".
- **Records.** Theorem-page record hashes match: `47418dfb…` and `57dbdd69…`.
- **Lean commands.** The demo commands (clone, `lake build Demo.Basic`, Check.lean, `leanchecker`, record hash) all succeed.

## Not checked

- A screen reader itself. The accessibility tree stood in for it.
- Physical devices and real networks.
- `rekor-cli`, because Rekor here is the in-memory fake (log index 0).
- A real fetch from GitHub by the worker.
- The Kubernetes executor.
- Search at Mathlib scale.

## Commands and results

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse origin/integration` (start and end) | `bcc6ea0…`, unchanged |
| `cargo build --locked -p qed-web -p qed-worker -p qed-verify --bins` (shared target) | built (6 min, mostly waiting for the lock) |
| `qed-worker migrate`; `keygen` | `migrated` |
| `submit-project --local` without `--environment` ×5 | all `skipped`: "QED could not tell which Lean toolchain this needs" (the CLI does not read `lean-toolchain`) |
| the same with `--environment v4.36.0-core`; `ingest-catalogue` (v4.36.0, then v4.33.1 `--only members`); `drain` | demo pass, hidden pass, edge pass (16 listed, `Edge.todo` incomplete), broken fail, pairs good/members/zero pass, members on v4.33.1 pass |
| recheck: pass, then a re-check with `envs-bad` | `Recheck.*` → `failed`, latest verification `dd695c86` |
| `sign-head`; `verify-log` | "7 entries; every link and every stored attestation checks … signature valid, in the chain: true" |
| `python3 -I tools/follow.py … 55e4cf53…` | live until recorded, steps added, replaced in place (UX-3 fixed; UX2-11) |
| `POST /submit` ×3 (v4.37.0-rc1, v4.36.0 tag, the same again) | 422 with the reason and next step; 303; 303 to a second page |
| `POST /api/v1/statements/find` ×18 | UX2-1 table |
| `GET /api/v1/theorems?q=…` ×15 | docstring and name words found (UX-4 fixed) |
| `python3 -I tools/shoot.py … routes.json` (48 routes × 2 widths × 2 themes, axe each) | 0 axe violations, 0 overflow; clashing small targets only "Run a witness", "PEM", the module link (UX-13, known), and Rekor "0" |
| `check_site.py http://127.0.0.1:8487 … --quick` | exit 0, "0 problems in 30 page types x 2 widths x 2 themes" |
| `tools/keys.py`, `tools/ax.py` on the theorem, run, statement and submission pages | see Passes |
| `tools/slow.py` (4 pages) | see Passes |
| the theorem page commands run as written with elan | build ok; `Demo.uses_axiom : ∃ n, n > 5`; axioms `[propext, Demo.big, Quot.sound]`; hash `47418dfb…` equal |
| the Check.lean lines from 5 edge theorem pages | all run in Lean 4.36.0 |
| `sh tools/logchk.sh` (the /log commands) | "Signature Verified Successfully", "every entry hash matches", no broken link |
| `qed-verify witness keygen`, `witness run`, POST, `register-witness`, POST | `unknown_witness` with the form link, then `agreement: agree`, 36 hashes |
| `curl …/files/environment.json` beside `.attestation.steps[]` | mismatch both ways (UX2-5) |
| `curl /api/v1/theorems/local-recheck-…/Recheck.zero_add'` | `failed` with `kernels_accepted: 6` (UX2-8) |
| contrast of `.k.adv` (WCAG formula, tokens from `site.css`) | 2.50 / 1.77 light, 3.35 / 2.08 dark (UX2-3) |

The screenshots and evidence for these findings are in `/tmp/ux2-pr30/shots`: `statement-example-nomatch_390_light.png`, `advisory-marks_390_{light,dark}.png`, `pair-placeholders_390_light.png`, `env-served-for-run-44ff154f.json`, `statement-ite_390_light.png`, `statement-comp_390_light.png`, `native-axiom_390_light.png` and `theorem-delisted_390_light.jpg`.

not clean
