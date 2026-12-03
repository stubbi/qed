# PR #30 round 3: correctness and data (COR3)

Reviewer lens: what QED records and lists, and whether it is true. That covers listings over time,
the database, statements, identifiers and records, and docs. Head reviewed: `b1165bc`. I ran
`git fetch origin` at the start and at the end. `HEAD`, `origin/integration` and the PR head were
`b1165bc` both times, and the worktree stayed clean. CI run 47022373329 on `b1165bc` passed all four
jobs: `rust`, `pipeline`, `image (web)` and `image (worker)`.

Setup:
- Postgres 16 under `/tmp/cor3/pg`, Unix socket only, port 55421.
- qed-web on 127.0.0.1:8421.
- The shared target, with unmodified builds only.
- Environments (worker file names `env-*.json`):
  - the r1 `env-test-v4.36.0-core` and `env-test-v4.33.1-core`;
  - `v4.36.0-alt` and `v4.36.0-alt2`, copies of v4.36.0-core under other ids (same toolchain, same kernels);
  - a `v4.36.0-core` copy whose lean4lean is a script that exits 1.
- Data:
  - `qed-worker migrate`, run twice;
  - a clone of the demo project in `/tmp/cor3/demo` and a private copy, both through `submit-project --environment v4.36.0-core --local`;
  - the corpus's good pair on v4.36.0 and v4.33.1, its disproof pair and its hypothesis pair, queued in the engine's format;
  - `drain` with the local executor, then `sign-head` and `verify-log`.

The session stopped once while a drain was running. The verify job it held was released by the
next `drain` ("released jobs whose lease ran out", released 1) and ran again. Every local run I count
used `/tmp/cor3/work` or ended as expected, so the `/var/tmp/qed-run-*` clean-up did not touch any
result below.

## Summary

| ID | Severity | Title |
| --- | --- | --- |
| COR3-01 | High | After a run in another environment the candidate stays `running` for ever, and the listing moves to that environment (the COR2-06 fix) |
| COR3-02 | High | The printer drops `_root_` when a bound variable shadows a constant: Lean's `id = _root_.id` is listed as `id = id` |
| COR3-03 | High | Submitting an older commit rolls every theorem back to that commit's statement (COR2-02, the submission path) |
| COR3-04 | Medium | Numerals of other types and `∃` binder types are not shown: core alone gets `1 = 2`, `0 - 1 ≠ 0` and `∃ x, x < 0` listed as verified |

## Round 2 findings in this lens: status at `b1165bc`

| Finding | Status | Evidence |
| --- | --- | --- |
| COR2-01 | Fixed | 50 fixtures pass and read back on both toolchains (`statements` test, below). My arrow and precedence cases print correctly: `-a * b = -(a * b)`, `(-a) ^ 2`, `((p ↔ q) ↔ r) → …`, `¬∃ n, n < 0`, `(let x : Nat := 2; x + x) = 4`. A new defect is in COR3-02 |
| COR2-02 | Fixed for re-checks of an older candidate. Not fixed when an older commit is *submitted* later | COR3-03 |
| COR2-03 | Fixed | `corpus-h/QED.Statement.main` reads `∀ (n : Nat), n + 0 = n` |
| COR2-04 | Fixed | `release_expired` takes the state from `released` (`jobs.rs:268-273`). The new lease case passes in the qed-core tests |
| COR2-05 | Fixed | `d.verification_id = v.id` guard (`theorems.rs:44`, `:418`). `tests/taken_back.rs` exists |
| COR2-06 | Fixed for the case the test models. The fix causes COR3-01 in the real worker flow | COR3-01 |
| COR2-07 | Fixed | v4.33.1 pair: `kernels 2, kernels_accepted 2, kernels_advisory 5`, seven verdicts including "Lean default 4.36" |
| COR2-08 | Fixed | The disproof record has module `QedSubmission`, line 2 |
| COR2-11 | Fixed | `project_names` passes 4 of 4 with a `?host=…&port=…` URL |
| COR2-12 | Fixed | The wording is by what was sent (`api.rs`) |

## Findings

### COR3-01 High: after a run in another environment the candidate stays `running` for ever, and the listing moves

**Where.**
- `crates/qed-core/src/db/record.rs:346-360`: `elsewhere` skips `set_candidate_state` when the candidate last passed in another environment.
- `crates/qed-worker/src/verify.rs:148`: the candidate is set to `running` before every run.
- `crates/qed-worker/src/sweep.rs:49`: a sweep sets it to `queued` before that.
- `record.rs:266-305`: the listing is written before `elsewhere` is computed, and is not gated by it.

**What is wrong.** The COR2-06 fix leaves the candidate's state as it finds it. In the worker the
state at that point is always `running`, because `verify::run` set it. A run in another environment
is exactly what an environment sweep does. So every candidate the sweep re-runs ends `running` and
never finishes, whatever the result.

Consequences, all shown below:
- **The daily sample never picks these candidates again.** It takes `c.state = 'verified'` (`sweep.rs:91`).
- **Later environment sweeps skip them too.** Those take `('verified', 'failed')` (`sweep.rs:76`).
- **The submission never finishes.** Its record says `state: running`, `finished: false` and `poll_after_seconds: 30`, with `running: null`, and an agent polls for ever.
- **The listing moves.** A *pass* in the other environment moves every theorem to that run. docs/verification.md:525 says "a run in another environment, changes no listing". After the move, a rejection in the candidate's own environment (the one its payload names) takes nothing back, because take-backs need the environment the listing rests on.
- **A taken-back theorem comes back.** A pass in a new environment of the same toolchain relists it as `verified` while its candidate stays `running`.

An infrastructure error in such a job ends in `LEFT_BEHIND` (`jobs.rs:196-206`) after five attempts,
which marks a candidate verified in its own environment as `fault`.

This hits production on day one. The catalogue has `v4.33.1-core` and `v4.33.1-mathlib-…` with the
same toolchain, so each environment's first sweep re-runs the other's candidates. The test
`a_run_in_another_environment_leaves_the_candidate_alone` calls `record()` with the candidate still
`verified`, so it never sees the `running` state the worker sets.

**Evidence.**
1. Five candidates passed in `v4.36.0-core`. I queued the sweep exactly as `schedule()` queues it (kind `sweep`, payload `{"reason":"environment","environment":"v4.36.0-alt"}`, key `sweep:environment:v4.36.0-alt`), then ran `drain` with the alt environment loaded:

```
external_id        | candidate_state | job_state | result | environment_id
/tmp/cor3/demo@7c1b8a1… | running    | done      | pass   | v4.36.0-alt
/tmp/cor3/pdemo@7c1b8a1…| running    | done      | pass   | v4.36.0-alt
good-436           | running         | done      | pass   | v4.36.0-alt
dis-436            | running         | done      | pass   | v4.36.0-alt
hyp-436            | running         | done      | pass   | v4.36.0-alt   (after a released lease and a re-run)
theorems of local-demo-…, local-pdemo-…, corpus-d: latest verification now in v4.36.0-alt
```

2. A submission row for the demo candidate, then `GET /api/v1/submissions/<id>`:

```
{'state': 'running', 'reason': None, 'finished': False, 'queue_position': None, 'poll_after_seconds': 30, 'running': None}
runs [('pass', '2026-12-03T03:01:36Z'), ('pass', '2026-12-03T02:57:22Z')]   listed 6
```

3. A sample sweep in `schedule()`'s shape (`{"reason":"sample","size":20}`) gave `"message":"sweep","reason":"sample","enqueued":1`. It picked only `good-433`, the one candidate not swept. The 16 listed theorems of the other four projects are never sampled.

4. I queued a verify job for the demo with no environment (the sample's shape), using the copy where lean4lean rejects:
   - the run is `fail` in `v4.36.0-core`, "kernel:lean4lean: the kernel rejected it (exit 1)";
   - the candidate is still `running`;
   - all seven theorems stay `verified`, `incomplete` or `conditional` on the `v4.36.0-alt` pass.

5. Next, a fresh pair `good2-436`:
   - it passed in core;
   - the rejecting kernel in core took it back (theorem `failed`, candidate `failed`);
   - then the `v4.36.0-alt2` sweep ran (`enqueued 1`; only this candidate, because all the others are `running`). The theorem is `verified` again on `v4.36.0-alt2`, and the candidate is `running`.

**Smallest fix.**
- Decide "elsewhere" before the listing, and gate both the listing upsert and the candidate state with it.
- For a run elsewhere, put the candidate back to its state before the job, not leave `running`. For example, have `verify::run` keep the prior state and restore it in `record()` and in `LEFT_BEHIND`.
- Have the sample run in the environment the listing rests on.
- Add a worker-level test: pass in A, sweep in B, then candidate `verified`, listing on A, and the sample picks it.

### COR3-02 High: the printer drops `_root_` when a bound variable shadows a constant

**Where.** `crates/qed-verify/src/pretty.rs:696` (`Expr::Const(n) => self.const_name(n)`) and `:792` (`fresh` avoids only the names of enclosing binders).

**What is wrong.** A constant is printed by its full name even when a bound variable in scope has
that name, so the variable captures it. Lean's own `#check` writes `_root_.id`. QED's text is a
different proposition from the one Lean checked. In this case that proposition is false: take
`id := Nat.succ`.

This breaks AGENTS.md principle 2. It also breaks docs/verification.md:294-306, which says the text
reads back as the same term. The 50 fixtures have no such case. Any root-level constant can be
shadowed this way, a project's own too, so a submission can get a false-looking statement listed as
verified with every kernel accepting.

**Evidence.** Project `/tmp/cor3/pp` at `1a227c5`, through `submit-project` and `drain` (v4.36.0-core, every kernel ok):

```
source:   theorem PP.capture (id : Nat → Nat) (h : id = _root_.id) : id 1 = 1
Lean #check: PP.capture : ∀ (id : Nat → Nat), id = _root_.id → id 1 = 1
QED:      ∀ (id : Nat → Nat), id = id → id 1 = 1
GET /api/v1/theorems/local-pp-088351c840f4/PP.capture -> "theorem PP.capture : ∀ (id : Nat → Nat), id = id → id 1 = 1", verified, 6 of 6
<meta name="description" content="PP.capture in pp, verified by QED on 3 Dec 2026. Lean statement: ∀ (id : Nat → Nat), id = id → id 1 = 1">
read back (the statements test's #same, run by hand against the compiled module):
  error: PP.capture reads back as ∀ (id : Nat → Nat), id = id → id 1 = 1
         not ∀ (id : Nat → Nat), id = _root_.id → id 1 = 1
```

**Smallest fix.**
- When a constant's name, or its first component, equals the name of a variable in scope, print it as `_root_.<name>`, as Lean does.
- Or pick the binder name with `fresh` against the constants its body mentions.
- Add `PP.capture` to `Stmt.lean`.

### COR3-03 High: submitting an older commit rolls every theorem back to that commit's statement

**Where.** `crates/qed-core/src/db/record.rs:413-419`: a theorem moves when the new run's candidate
was not created before the current one's (`cc.created_at > nc.created_at`). docs/verification.md:517-520
states this rule.

**What is wrong.** The ordering key is when someone submitted the commit, not how old the commit is.
COR2-02's harm happens whenever an older commit is submitted after a newer one. Anyone can submit any
commit of a public repository through `POST /api/v1/submissions`, MCP or the site. A plausible
honest case is an author who submits the commit cited in their paper. Every theorem page, API record
and statement hash then moves back to that commit's statement and build, until someone submits a
newer commit again. Theorems the old commit lacks stay on the newer build, so one project page mixes
two commits. ADR 0002 ("a changed statement is a new entry with a new DOI") and the COR-13 fix assume
that a changed statement stays changed. The round 2 fix suggestion also named "whose build commit is
newer".

**Evidence.** Demo copy with commits `4b50763` (oldest) < `7c1b8a1` < `8f5b647` (`add_comm'` restated as `b + a = a + b`).
1. Submit and drain `8f5b647`: `Demo.add_comm'` is `∀ (a b : Nat), b + a = a + b`, `4ada99c9efb1`, commit `8f5b647`.
2. Submit and drain `4b50763` (`submit-project --environment v4.36.0-core --local`, what a submission does):

```
Demo.add_comm'        | verified | ∀ (a b : Nat), a + b = b + a | 4b50763e2e4d… | 82ad10207388
Demo.double_add …     | verified | …                            | 4b50763e2e4d…
Demo.mul_one'         | verified | ∀ (n : Nat), n * 1 = n       | 8f5b647d9cb0…   (not in 4b50763)
GET /api/v1/theorems/local-demo-8ba347a05d04/Demo.add_comm%27 -> statement "… a + b = b + a", commit 4b50763e…
```

**Smallest fix.**
- Order by the commit. For example, move a theorem to a new subject only when its commit has the current one as an ancestor. A local checkout or the fetch step can record that ancestry.
- Or record the commit date at the fetch step and compare that.
- Without either, never move a listed theorem to another commit's run that is not the newest commit QED has seen for that project.
- Add a `record()` test: pass c2, then pass c1 under a candidate created later, and the theorem stays on c2.

### COR3-04 Medium: numerals of other types and `∃` binder types are not shown

**Where.**
- `crates/qed-verify/src/pretty.rs:442` and the `atom` case for `OfNat.ofNat`: the type argument is dropped.
- `:833` (`∃ {names}, {b}`): no binder type.
- docs/verification.md:294-306: "Two departures from Lean's default printing keep the text readable back as the same term".

**What is wrong.** The type of a numeral and the binder type of `∃` are elided, as Lean's
`#check` does. Where nothing else fixes the type, the text reads back at `Nat` and states another
proposition, often a false one. QED departs from Lean for coercions precisely to keep the text
readable back. SEC2-04 was fixed because a verified theorem read `1 = 2`. Core alone still gets that
text.

**Evidence.** The same project, every kernel ok, through the worker and the site:

```
theorem PP.one_eq_two : (1 : Fin 1) = 2 := rfl        -> "theorem PP.one_eq_two : 1 = 2", verified, 6 of 6
   <meta name="description" content="PP.one_eq_two in pp, verified by QED on 3 Dec 2026. Lean statement: 1 = 2">
theorem PP.int_sub : (0 : Int) - 1 ≠ 0                 -> "0 - 1 ≠ 0"     (false over Nat)
theorem PP.exists_neg : ∃ x : Int, x < 0               -> "∃ x, x < 0"     (false over Nat)
theorem PP.fin_five_eq_two : (5 : Fin 3) = 2           -> "5 = 2"
theorem PP.uint : (300 : UInt8) = 44                   -> "300 = 44"
GET /api/v1/statements/find?statement=theorem t : 1 = 2 -> "Probably. QED has verified a theorem whose statement is the same …", exact: PP.one_eq_two
read back: fin_five_eq_two, int_sub, int_add, div_int, uint, exists_prop, nil_eq each "reads back as … not …"
```

**Smallest fix.**
- Print a numeral whose type is not `Nat` with its type, as `(1 : Fin 1)`, where Lean's elaboration would not get the type back. The simplest rule is the top-level numerals of an `=`, `≠` or `<` whose other side gives no type.
- Print an `∃` binder with its type when the type is not `Nat` or the variable is unused (`∃ (x : Int), …`).
- Add these cases to `Stmt.lean`.
- Until then, correct docs/verification.md:294 to say which text does not read back.

## Read with no finding

- **Migration 0106:**
  - The trigger fires on insert and on an update of `latest_declaration_id` only, so a take-back queues nothing.
  - Lookups join `t.latest_declaration_id = s.declaration_id` with `status in (verified, conditional)` and `visibility = 'public'`, so moved, taken-back and private theorems are not found.
  - `index_pending` is idempotent across replicas.
  - On this database: 73 rows, 0 pending after qed-web ran.
- **Summary views (0105):** public, listed rows only. They match the listing after take-backs.
- **DOI resolver:**
  - the theorem's own project only, and no `sorryAx` (`doi.rs`);
  - a taken-back theorem keeps its DOI target on its page, which says `failed`.
- **The log.** `verify-log`: "19 entries; every link and every stored attestation checks", and the signed head of seq 19 is valid.
- **Polarity.** The disproof pair has `polarity: disproof`, statement `¬∀ (n : Nat), n = 0` and module `QedSubmission`.

## Commands run

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse HEAD origin/integration` (start and end); `gh api …/pulls/30` | `b1165bc` each time |
| `gh api repos/stubbi/qed/actions/runs?head_sha=b1165bc…` and its jobs | run 47022373329: rust, pipeline, image (web), image (worker) all `success` |
| `cargo build --locked -p qed-web -p qed-worker -p qed-verify` (shared target) | ok, 2m03s |
| `cargo test --locked -p qed-core -p qed-worker -p qed-verify --no-run`, then the binaries against Postgres 16 | qed-core lib 86 pass; qed-worker lib 31 pass; `project_names` 4 pass with a `?host=` URL; qed-verify lib 40 pass |
| `statements` test, `QED_TEST_ENV` = r1 v4.36.0 and v4.33.1 | 1 of 1 on both (6.8 s, 11.3 s) |
| `qed-worker migrate` twice | 12 migrations (1–4, 101–106, 201, 202); second run a no-op |
| `submit-project` (demo, private copy, pp, two more demo commits); 5 pairs by SQL; `drain` (12 times) | as in the findings. The first drain skipped everything because the environment files lacked the `env-` prefix (my setup error) |
| sweep jobs in `schedule()`'s shape (environment `v4.36.0-alt`, `v4.36.0-alt2`; sample) | COR3-01 |
| `qed-verify run --env env-v4.36.0-core.json --spec pp-spec.json` (two commits) | pass; the texts quoted in COR3-02 and COR3-04 |
| Lean v4.36.0 `#check` and a read-back file (the statements test's `#same` elaborator) against the compiled `PP.Basic` | as quoted |
| qed-web: `/t/…`, `/api/v1/theorems/…`, `/api/v1/submissions/…`, `/api/v1/statements/find` | as quoted |
| `qed-worker sign-head`; `verify-log` | 19 entries check; signature valid |

Not run:
- the attack corpus, which the security lens covers;
- the qed-web, qed-doi and qed-review test suites, for disk space, and the experience lens covers them;
- clippy, fmt and `cargo deny`, which CI ran green;
- the Kubernetes executor.

Clean-up: qed-web stopped by PID. Postgres stopped with `pg_ctl`. `/tmp/cor3` deleted.

not clean
