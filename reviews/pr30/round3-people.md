# Round 3, people: stubbi/qed PR #30 at b1165bc

Reviewer: a fresh agent. Lens: the people who use QED. Prefix: UX3. Date: 3 Dec 2026.

Head: `git fetch origin` at the start and at the end. `origin/integration` was `b1165bc3e764` both times.

CI for `b1165bc`: run 47022373329, `completed success` (rust, pipeline, image web, image worker).

Verdict: not clean. There is 1 High, 3 Medium and 3 Low findings.

## Method

- **Build.** `cargo build --locked -p qed-web -p qed-worker -p qed-verify --bins` in the shared target. The binaries are hard-linked into `/tmp/ux3/bin`. Each one contains this head's strings, for example "Probably disproved" and "one axiom per use".
- **Database.** Postgres 16 on a Unix socket only, at `/tmp/ux3/pg`, port 55441. It held two databases:
  - `e2e`, filled by the engine;
  - `seed`, filled by `qed-seed --reset`.
- **Site.** `qed-web` served `e2e` on port 8441 and `seed` on port 8442.
- **Seeding through the engine** (`docs/integration.md`, "End to end"):
  - `qed-worker migrate` and `keygen`;
  - `submit-project --local --environment v4.36.0-core` for these projects:
    - the demo project;
    - a private copy (`hidden`);
    - `arith`, which I wrote: 20 theorems in the forms mathematicians write;
    - `edge`: `if`, tuples, list literals, coercions, `∘`, `min`;
    - `nd`: a project axiom named like `native_decide`'s;
    - `broken`: a project that does not build;
  - `ingest-catalogue` for a 3-item catalogue: a proof, and two disproofs written with `¬`;
  - the catalogue's proof once more on `v4.33.1-core`;
  - `drain`, then `verify-log`: "7 entries; every link and every stored attestation checks … signature valid, in the chain: true".
- **Following runs.** I made web submission rows for `arith` and `broken`. I followed each in headless Chrome at 390 px (mobile, touch), the way a person does: reload the submission page, open the run, and watch it update.
- **Browser.** Chrome headless through Playwright:
  - axe-core 4.10.3, checked against npm's sha512 integrity;
  - 20 engine-data routes × 390/1280 px × light/dark;
  - a WCAG 2.5.8 target check with the spacing exception;
  - a keyboard walk;
  - Slow 3G and 3G with 4× CPU.
- **"Already proved?"** 120 inputs over REST, and the same inputs on the page for the cases below. They include Lean 4.36's own `#check` output for each theorem.
- **Reproduction.** I ran the theorem page's "Check it yourself" commands as written, with elan.
- **Repository checker.** `tests/e2e/check_site.py --quick` against the seed site.

## Round 2 findings in this lens, at this head

| Round 2 | Now |
| --- | --- |
| UX2-1 "Already proved?" | **Fixed for QED's own text form.** These now answer "Probably" for engine-printed statements:<br>• `theorem add_comm (a b : ℕ) : a + b = b + a`, also as `lemma` and `example`;<br>• the same with `:= by omega`, a docstring, `@[simp]`, `{a b : ℕ}` or renamed variables;<br>• `∀ a b : ℕ, …` and `forall a b : Nat, …`;<br>• `(n : ℕ) (hn : 0 < n) : n ≠ 0`, `(p q : Prop) (h : p ∧ q) : q ∧ p`;<br>• `l.reverse.reverse`, `n^2 = n*n`, `a <= b <-> …`, `¬(n < 0)`.<br>"Probably disproved" works for `∀ n : ℕ, n = 0` and `(l : List ℕ) : l.reverse = l`.<br>New problems: a false positive (UX3-1), and misses on Lean's own printed form (UX3-2) |
| UX2-2 v4.33.1 verdicts | **Fixed.** `/t/corpus/Cat.S_zero.main` on its v4.33.1 run shows 7 verdicts, including "Lean default 4.36 … advisory", and says "2 of 2 counted kernels accepted; 5 advisory kernels also ran" |
| UX2-3 advisory contrast | **Fixed.** Advisory marks are 12 px high (counted marks are 22 px), with opacity 1 and the full ink colour: `rgb(20,25,32)` in light, `rgb(231,234,226)` in dark (`shots/strip-v4331_{light,dark}.png`) |
| UX2-4 pair provenance | **Fixed.** The page has a Commit row (`e2cead130368`) and `git checkout e2cead13…`. "Proof source" names `statements/zero.lean` and `proofs/zero.lean`. There are no placeholders |
| UX2-5 `environment.json` | **Fixed.** The run in `v4.36.0-core-b` lists the kernels it ran |
| UX2-6 printer | **Fixed** for `if … then … else`, tuples, list literals, applied `∘` and coercions. Two departures remain: `Max.max`/`Min.min`, and field notation (UX3-2) |
| UX2-7 `native_decide` | **Fixed** for real uses: the axiom's statement and its meaning are shown. A project can borrow that meaning for its own axiom (UX3-3) |
| UX2-8 | Outside this lens. Not re-tested |
| UX2-9 to UX2-12 | Known Lows in `lows.md`. Still hold. Not raised again |

## High

**UX3-1. A statement page cannot say what an `∃` ranges over, and "Already proved?" answers "Probably" for a false statement because of it.**

Where:
- `crates/qed-verify/src/pretty.rs`: `∃` binders are printed without their type.
- `crates/qed-core/src/read/statement.rs:556`: `UNTYPED = ["∃", "∃!", "fun"]`. The shape drops the binder type the person gave.
- `docs/integration.md:606` makes this a rule: "`∃ n : T` and `∃ n`".
- The answer text is in `crates/qed-web/src/api.rs:2072`.

What is wrong:
- `Arith.exists_neg` is `∃ x : Int, x < 0`. It is stored and shown as `theorem Arith.exists_neg : ∃ x, x < 0`.
- On the theorem page, a reader cannot tell whether `x` is a natural number, for which the statement is false, or an integer.
- Lean reads the shown text back as a statement about `Nat`. So it is not "readable back as the same term", which is what `docs/verification.md:294` and commit `54ab6bc` promise:

  ```
  $ lean R.lean        # theorem readback : ∃ x, x < 0 := ⟨-1, by decide⟩
  R.lean:1:34: error(lean.synthInstanceFailed): failed to synthesize instance of type class
    Neg Nat
  ```

- "Already proved?" drops the type the person wrote, so a false statement matches the integer theorem:

  ```
  theorem t : ∃ n : ℕ, n < 0     Probably   exact=['Arith.exists_neg']
  theorem t : ∃ x : ℝ, x < 0     Probably   exact=['Arith.exists_neg']
  theorem t : ∃ x : ℤ, x < 0     Probably   exact=['Arith.exists_neg']
  ```

  The page says: "Probably. QED has verified a theorem whose statement is the same once the theorem name, the names of bound variables and spellings such as Nat for ℕ are set aside." See `shots/exists-nat-neg_390_light.png`. The type was set aside too, and the page does not say so.
- The advice "compare the type hash to be sure" cannot be followed on the site:
  - The theorem page shows neither hash. `grep -c '29af4b8b' exists_neg.html` gives 0, and the same holds for `00df2f1a`.
  - Nothing on the site computes a hash for the person's own statement.
- With Mathlib the same path matters more. A real-number theorem stored as `∃ x, x ^ 2 = 2` would answer "Probably" to `∃ q : ℚ, q ^ 2 = 2`. This follows from the same code; I could not run it without Mathlib.

Who is affected: a mathematician who asks whether a statement is proved. They are told "Probably" for a false statement. They then open a theorem page whose statement does not say what was proved. This breaks principle 1 ("Only what we verified") and the rule "QED shows exactly what Lean checked".

Smallest fix:
- Print `∃` binder types in the stored text, as Lean does with `pp.funBinderTypes`: `∃ (x : Int), x < 0`. Lean reads that back as the same term (checked above).
- Keep a given binder type in the shape. Raise `shapes::VERSION` so the stored rows are computed again.
- Until a hash can be compared on the site, drop "compare the type hash" from the answer people see, or show the type hash on the theorem page.
- Add an `∃` over `Int` to `tests/fixtures/statements/Stmt.lean`, and a `find_statement` test that `∃ n : ℕ, n < 0` does not match it.

## Medium

**UX3-2. "Already proved?" answers "No match" for statements written as Lean 4.36 prints them.**

Where: `crates/qed-core/src/read/statement.rs` (`resolve`, `tokens`, `shape`) and the printer (`Max.max`, field notation).

What is wrong: the stored text uses `List.length (l ++ m)` and `Max.max a b`. The shape resolves dot notation only on a bound variable (`l.length`). So a statement pasted from Lean's own `#check` or infoview is not found.

Each Lean form below is from `lake env lean Check.lean` on the verified project. QED lists every one of these theorems:

```
∀ (l m : List Nat), (l ++ m).length = l.length + m.length     No match   (closest: 0.86)
theorem t : [1, 2, 3].length = 3                               No match
theorem t (x : ℕ) (f : ℕ → ℕ) : (x, f x).fst = x               No match   (closest: 0.83)
∀ (a b : Nat), max a b = max b a                               No match   (closest: 0.75)
theorem t (a b : ℕ) : min a b ≤ a                              No match   (closest: 0.86)
theorem t (n : ℕ) : -↑n + ↑n = 0                               No match
theorem t (n : ℕ) : -(n : ℤ) + n = 0                           No match
Arith.two_mul' : ∀ (n : Nat), 2 * n = n + n                    No match   (the form #check prints)
```

Only QED's own text matches, for example `Max.max a b = Max.max b a` and `List.length [1, 2, 3] = 3`.

The docs promise more:
- `docs/integration.md:606` says the shape reads "chained dot notation".
- `docs/verification.md:294-296` lists field notation and coercions as the only departures from Lean. `max a b` printed as `Max.max a b` is not on that list.

Who is affected: a person who copies a goal or a `#check` line from Lean. They are told "No match" for a theorem QED lists word for word in Lean's form.

Smallest fix:
- In the shape:
  - resolve `(e).f` and `[…].f` as well as `x.f`;
  - read `max`/`min` as `Max.max`/`Min.min`;
  - read `↑x` and `(x : T)` as one coercion;
  - strip a leading `Name :` or `@Name :`.
- Print `max a b` as Lean does.
- Add the `#check` output of each fixture in `tests/fixtures/statements/Stmt.lean` to `tests/find_statement.rs` as inputs that must find their theorem.

**UX3-3. A project's own axiom can carry the "native_decide" explanation, and "Already proved?" calls a match on it "verified".**

Where:
- `crates/qed-core/src/read/mod.rs:65-68`. Any axiom whose name contains `._native.native_decide.ax_` or `.native_decide.ax_` gets the meaning.
- `crates/qed-web/src/api.rs:2072` gives the same answer for conditional matches.

What is wrong: Lean 4.36 accepts an axiom with that name written by hand. Project `nd` contains:

```
axiom Nd.five._native.native_decide.ax_1_1 : 2 + 2 = 5
theorem Nd.five : 2 + 2 = 5 := Nd.five._native.native_decide.ax_1_1
```

`/t/local-nd-8bc40fb1db21/Nd.five` (`shots/nd-five_390_light.png`) says: "The proof uses native_decide: Lean's compiler compiled a decision procedure and ran it, and this axiom states the result. It trusts the compiler and the code it ran, which no kernel checked." It then shows `axiom Nd.five._native.native_decide.ax_1_1 : 2 + 2 = 5`.

No compiler ran anything. A real use looks different:
- `Arith.big_native`'s axiom states `Decidable.decide (2 ^ 64 % 7 = 2) = Bool.true`.
- A real use has no source line of its own.

"Already proved?" for `theorem t : 2 + 2 = 5` answers: "Probably. QED has verified a theorem whose statement is the same…". The answer does not say that the match is conditional. Only the row's tag does (`shots/two-plus-two_390_light.png`). Commit `08da384` promised that conditional results are "named as such on every surface".

Who is affected: a reader of a conditional theorem. They are told that a project's own assumption is a compiler-trust note.

Smallest fix:
- Give the native_decide meaning only to an axiom that has no declaration range in the module and whose statement has the form `Decidable.decide p = Bool.true`.
- For any other axiom, say that the project declares it.
- When every match is conditional, say so in the answer: "QED has verified, conditional on an axiom, …".

**UX3-4. After a run in another environment, a submission says "Running" forever, and sweeps skip it.**

Where:
- `crates/qed-core/src/db/record.rs:346-360` (commit `9ab984a`, the COR2-06 fix). When `elsewhere` is true, the candidate is left as it is.
- `crates/qed-worker/src/verify.rs:148` set it to `running` when the run started.
- `crates/qed-worker/src/sweep.rs:49` requeues only `new`, `verified`, `failed`, `fault` and `skipped` candidates.

Evidence: I re-verified the `arith` submission in `v4.36.0-core-b`, which is `v4.36.0-core` under another id. That is what an environment sweep does (`sweep.rs`, "environment").

```
select state from candidates where id='d519e5d8-…'      →  running
verifications:  v4.36.0-core pass 03:57,  v4.36.0-core-b pass 04:11
```

- `/submit/962ff5d7-…` says "Running. A worker is running the verification now." above two passed runs (`shots/submission-stuck-running_390_light.png`).
- `GET /api/v1/submissions/962ff5d7-…` gives `"state": "running"`.
- The catalogue candidate `zero` is in the same state after its v4.33.1 run.
- The unit test `a_run_in_another_environment_leaves_the_candidate_alone` sets the state to `verified` without passing through `verify.rs`. So it cannot see this.

Also from this commit: its message says the run "changes neither the listing nor the candidate". After a pass, the listing does move:
- `Cat.S_zero.main` now points at its v4.33.1 run. Its page went from "6 of 6 counted kernels" to "2 of 2 counted kernels accepted; 5 advisory kernels also ran".
- The `arith` theorems point at the `-b` run.

Smallest fix:
- When `elsewhere` is true, put the candidate back to its state before the run, for example the result of its last run in its own environment.
- Test the path through `verify.rs`, starting from `running`.
- Make the commit's description match what happens to the listing after a pass, or make the listing match it.

## Low

**UX3-5. The "Already proved?" page tells people to "see disproved".**

`api.rs:2074` and `api.rs:2084`: "…are set aside: see disproved." On the web page there is no "disproved"; the heading is "Disproofs of this statement" (`shots/disproved_390_light.png`). This is the API's field name in text for people.

Fix: pass `text_given`, or a surface flag, into the wording, and say "see Disproofs of this statement below" on the page.

**UX3-6. The live run view keeps stale parts.**

- **The breadcrumb.** After the recorded page replaces the live one, the breadcrumb still reads "Run e2fb6530", the live run's id. The address and the heading say `b4e0503b…` (`shots/follow/arith-0182.png`). `site.js:163` replaces only `article[aria-labelledby='h-run']`. A reload shows "Run b4e0503b".
- **The kernel strip.** While a run is under way, the strip shows six "not run" marks, although Lean default, Lean paranoid and nanoda have passed: "7 of 8 steps passed; 8. Kernel: lean4lean: running" (`shots/follow/arith-0147.png`). `read/verifications.rs:85` gives a running run `'[]'::jsonb as kernels`.

Fix:
- Replace the breadcrumb's last item in the `done` handler too.
- Build a running run's marks from its `run_steps`, or hide the strip until the run is recorded.

**UX3-7. Other common spellings miss.**

These all answer "No match":
- `theorem em (p : Prop) : p ∨ (¬p)`;
- `(m n : ℕ) (hm : m % 2 = 1) (hn : n % 2 = 1) : (m * n) % 2 = 1`;
- `(p q : Prop) : p /\ q -> q /\ p`. Lean 4 core accepts `/\` and `\/`.

The listed theorems are `Demo.em'` and `Arith.odd_mul_odd`, and `Arith.and_swap'` for the last one. The first two only add brackets that change nothing.

Fix:
- Drop brackets around a `¬` term.
- Drop brackets around an operand of a left-associative operator at the same precedence (`*`, `%`, `/`).
- Map `/\` and `\/` to `∧` and `∨` in `tokens`.

## Passes

- **axe-core.** 0 violations on 20 engine-data routes × 390/1280 × light/dark (80 checks). The routes include:
  - the native_decide and fake-axiom pages, with their `pre` blocks;
  - the disproof and pair pages;
  - the failed and passed run pages, and the submission page;
  - three "Already proved?" answers;
  - project, log, about, submit and status.

  Every route has one `h1`, and no route scrolls sideways.
- **Target size.** The WCAG 2.5.8 check with the spacing exception found no clash on those routes.
- **Repository checker.** `check_site.py --quick` on the seed: "0 problems in 32 page types x 2 widths x 2 themes".
- **Keyboard.** On the statement answer page: skip link, header, modes, textarea, Check, then the matched theorem. There is a 2 px solid ring on every stop and no trap.
- **Reproduction.** I ran the `Arith.length_append'` page commands as written:
  - clone, checkout and `lake build Arith.Basic`: ok;
  - `#check`: `∀ (l m : List Nat), (l ++ m).length = …`;
  - `#print axioms`: `[propext]`, which matches the page;
  - `lake env leanchecker Arith.Basic`: exit 0;
  - record hash `5f575fdc…`, equal to the page.
- **Live run.** At 390 px the submission page moved from "number 3 in the queue" to 2, to 1, then to "Running" with a run link. The run page added steps as they started. When the run was recorded, the page swapped in place, and the live region said "The run has finished: Passed." Two Lows remain: UX3-6 and the known UX2-11.
- **Weight and speed.**
  - Brotli HTML: theorem 5.2–5.6 kB, home 4.2 kB, run 10.2 kB, statement answer 2.4 kB.
  - Server time: 12–63 ms.
  - Slow 3G with 4× CPU: first contentful paint 1.5–1.9 s; total transfer 123–156 kB, mostly the five fonts. This is the same as round 2.
  - 3G with 4× CPU: first contentful paint 0.64–0.83 s.

## Not checked

- A screen reader itself.
- Mathlib-scale search, and statements that use Mathlib notation.
- A real fetch from GitHub.
- The Kubernetes executor.
- UX2-8, which is outside this lens.

## Commands and results

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse origin/integration` (start and end) | `b1165bc…`, unchanged |
| `gh api …/actions/runs?head_sha=b1165bc…`, then the run's jobs | CI `success`: rust, pipeline, image (web), image (worker) |
| `cargo build --locked -p qed-web -p qed-worker -p qed-verify --bins` | exit 0 |
| `qed-worker migrate`; `keygen` | `migrated` |
| `submit-project --local --environment v4.36.0-core` × 6; `ingest-catalogue` (v4.36.0, then v4.33.1 `--only zero`); `drain` × 4 | demo: 5 verified, 1 conditional, `Demo.todo` incomplete. arith: 19 verified and `big_native` conditional. edge: 8 verified. nd: conditional. broken: failed at `build:project`. Catalogue: 1 proof and 2 disproofs verified; zero on v4.33.1 passed |
| `qed-worker verify-log` | "7 entries; every link and every stored attestation checks … signature valid, in the chain: true" |
| `python3 -I tools/follow.py …` (arith, broken) | queue position counts down; steps added live; in-place swap; UX3-6 |
| `python3 -I tools/find.py` × 120 inputs (`inputs-*.txt`) | the UX2-1 row above; UX3-1, UX3-2, UX3-7 |
| `lake env lean Check.lean` (`#check` of every arith and edge theorem) | Lean's printed forms, used in UX3-2 |
| `lean R.lean` (read `∃ x, x < 0` back) | `failed to synthesize … Neg Nat` (UX3-1) |
| `lean T.lean` (an axiom named `…_native.native_decide.ax_1_1`) | accepted; a real use states `decide (…) = true` (UX3-3) |
| a verify job for the arith candidate in `v4.36.0-core-b`, then `drain` | candidate `running`; submission page "Running" (UX3-4) |
| `python3 -I tools/axe.py` (20 routes × 2 × 2) | "80 checks; 0 with a problem" |
| `python3 -I tools/target.py` | no clash |
| `python3 -I check_site.py http://127.0.0.1:8442 … axe.min.js --quick` | "0 problems in 32 page types x 2 widths x 2 themes" |
| `python3 -I tools/keys.py` (statement answer page) | focus order and ring as in Passes |
| `sh cmds.sh` (the theorem page commands) | all succeed; hash equal |
| `python3 -I tools/slow.py` (3 pages × 2 profiles) | as in Passes |
| `curl -H 'Accept-Encoding: br'` (8 URLs) | as in Passes |

The evidence is in `/tmp/ux3/shots`:
- `exists-nat-neg_390_light.png`;
- `nd-five_390_light.png`;
- `two-plus-two_390_light.png`;
- `disproved_390_light.png`;
- `submission-stuck-running_390_light.png`;
- `strip-v4331_{light,dark}.png`;
- `follow/arith-0147.png` and `follow/arith-0182.png`;
- `checksite/`.

not clean
