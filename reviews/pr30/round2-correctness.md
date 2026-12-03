# PR #30 round 2: correctness and the trust boundary (COR2)

Reviewer lens: correctness against the docs and ADRs, and the second independent review of the
trust boundary. Head reviewed: `bcc6ea0`. `git fetch origin` at the start and at the end: `HEAD` and
`origin/integration` are both `bcc6ea0`; the worktree stayed clean.

Setup:
- Postgres 16 under `/tmp/cor2/pg`, Unix socket only, port 55495;
- qed-web on 127.0.0.1:8405, and once in production mode (`QED_BASE_URL=https://qed.so`) on 8406;
- the shared target dir for every unmodified build and test;
- environments: copies of `envs-r1/env-test-v4.33.1-core.json` and `env-test-v4.36.0-core.json`
  (the r1 exporters), plus edited copies where lean4lean exits 1 ("a kernel that now rejects"),
  and one `v4.36.0-alt` environment of the same toolchain;
- data: `qed-worker migrate` (twice); the demo project (v4.36.0) and a private copy through
  `submit-project`; the corpus's good pair on v4.36.0 and v4.33.1, its disproof pair, and a
  hypothesis pair (`def main : Prop := ∀ n : Nat, n + 0 = n`), each queued in the engine's format;
  `drain` with the local executor; `sign-head`; `verify-log`.

Two outside events: another reviewer's clean-up stopped my qed-web twice and my Postgres once
(about 01:20 and 01:41 CET). I restarted them and counted nothing that happened while they were
down. My own `pkill -INT -f "qed-worker serve"` at about 01:17 CET (scenario C below) matched by
name, not by PID; if another reviewer had a `qed-worker serve` running then, it was stopped too.

## Summary

| ID | Severity | Title |
| --- | --- | --- |
| COR2-01 | High | The statement printer drops the parentheses of an arrow at the end of an operand: `¬(p → q)` is shown as `¬p → q` |
| COR2-02 | High | A re-verification of an older commit, which the daily sample now does, rolls every theorem back to that commit's statement and build |
| COR2-03 | Medium | A pair whose target is `def … : Prop` is listed with the statement `theorem X : Prop` |
| COR2-04 | Medium | A lease that runs out on the last attempt leaves the candidate `queued` for ever (COR-06, lease path) |
| COR2-05 | Medium | A taken-back theorem's API and MCP record say every kernel accepted, including the one that rejected |
| COR2-06 | Medium | A failure in another environment marks the candidate `failed` while its theorems stay listed; the daily sample never picks it again |
| COR2-07 | Low | On v4.33.1 five advisory kernels run; every surface says four and hides `lean-default-4.36` |
| COR2-08 | Low | A disproof names the challenge's module with the solution's line |
| COR2-09 | Low | The worker never reads `lean-toolchain`: `submit-project` and release-tag candidates without `--environment` are skipped |
| COR2-10 | Low | Doc claims that no longer hold (ADR 0003, AGENTS.md, architecture.md, integration.md) |
| COR2-11 | Low | `tests/project_names.rs` fails with the `DATABASE_URL` that `scripts/dev-db.sh` prints |
| COR2-12 | Low | `statements/find` by hash answers "QED compared the statement as text" |

## Round 1 findings: status at `bcc6ea0`

| Finding | Status | Evidence |
| --- | --- | --- |
| COR-01 | Fixed for the listing; two new defects next to it (COR2-05, COR2-06) | Scenarios A to E below |
| COR-02 | Fixed for the site and the worker's choice; the worker still reads no `lean-toolchain` itself (COR2-09) | Unsupported toolchain: `skipped`, "QED has no environment for leanprover/lean4:v4.99.0; it checks leanprover/lean4:v4.33.1, leanprover/lean4:v4.36.0" |
| COR-03 | Fixed | Production mode, no `QED_PISA_URL`: `POST /api/v1/check` with `1 = 2` answers 503 `not_available`; MCP `check_lean` answers `isError: true` with the same code |
| COR-04 | Fixed | Row 203 in `_sqlx_migrations`, then `qed-worker migrate`: "migrated", exit 0. The test `a_database_migrated_by_a_later_release_still_starts` passes |
| COR-05 | Fixed | Resubmitting with another environment: "enqueued 1", a new job; the same payload again: "enqueued 0", state unchanged |
| COR-06 | Fixed for `jobs::fail`; not for a lease that runs out on the last attempt (COR2-04) | |
| COR-07 | Fixed; advisory count off by one on v4.33.1 (COR2-07) | API `kernels: 2, kernels_accepted: 2, kernels_advisory: 4` for the v4.33.1 pair |
| COR-08 | Fixed for theorem pairs; wrong for hypothesis pairs (COR2-03) and a disproof's line (COR2-08) | The good pair shows `theorem QED.Statement.main : ∀ (n : Nat), n + 0 = n`, module `QedStatement`, both runs |
| COR-09 | Not re-checked; outside this lens | `tests/openapi.rs` exists |
| COR-10 | Fixed: sweeps are queued and run; what they re-run causes COR2-02 | `serve` queued `sweep:environment:v4.33.1-core`, `…v4.36.0-core`, `sweep:sample:86400:20790`; the sample queued 3 verify jobs |
| COR-11 | Fixed | The export step writes the describe lines; names must be export constants of modules the run built (`analysis::list`) |
| COR-12 | Fixed | Mutations M1 to M4 and M8 are caught (below) |
| COR-13 | Fixed | DOI on the old statement: 302 to `/v/f8402b1f…`, the newest public pass with that statement |
| COR-14 | Fixed in verification.md; ADR 0003 and AGENTS.md still state the old boundary (COR2-10) | |
| COR-15, 16, 17 | Deferred to the Low follow-up (lows.md) | |

Findings of other lenses where they touch data:
- **SEO-1:** fixed. The disproof pair's page says "Disproof of QED.Statement.main", the badge "QED: disproved", the API `polarity: "disproof"`.
- **SEO-2:** fixed for theorem targets, not for hypothesis targets (COR2-03).
- **SEO-3, AGT-1:** the new printer has COR2-01.
- **AGT-2:** fixed. "commutative", "Addition", "doubling" and "n * 1" each find their theorem.
- **AGT-3:** fixed. **AGT-9:** fixed; COR2-05 is a new mix-up.

### COR-01 scenarios, end to end

| Scenario | What I ran | Result |
| --- | --- | --- |
| A: pass, then fail | Same env ids, lean4lean exits 1 | Demo, `corpus` and `corpus-h` → `failed`, `noindex`, badge "not verified". Gone from sitemap, list, feed and `statements/find`. The page says when it was verified and when the re-check failed |
| B: fail, then pass | Same candidate, good env | All seven back (5 verified, conditional, incomplete); `first_verified_at` unchanged |
| C: other environment | `v4.36.0-alt`, same toolchain, lean4lean rejects; its environment sweep re-ran 5 candidates | All 5 runs `fail`; no listing changed; every candidate became `failed` (COR2-06) |
| D: statement change | New commit `b3739ea` restates `Demo.add_comm'`, then a fail re-check of the old commit | Nothing taken back, as documented. A *passing* re-run of the old commit rolls everything back (COR2-02) |
| E: private project | The private copy re-checked with the rejecting kernel | Only its private theorems → `failed`; public ones unchanged; the log entry shows "private" |

## The listing policy and the trust boundary, traced again at `bcc6ea0`

I traced the path from a step's output to the verdict row, the listing, the attestation and the
log entry:

- **Counting.** `counts`, `family`, `own` and `standard_axioms_only` come from the operator's
  environment file (`pipeline.rs` `kernels()`, outputs written before the step runs), never from
  the kernel. A verdict comes from the exit code only (`classify_kernel`). `RunResult::of_steps`
  fails on any counted `Rejected` and faults on a counted fault or skip. `counted_kernels` takes
  counted `Ok` kernel steps only. On v4.33.1 the declarations' kernel map holds the two counted
  kernels only.
- **Axioms.** They come from the export (`export.axioms(i)`).
  - A pair with any axiom outside the three standard ones is `Rejected` in `check_pair`.
  - The project's `Demo.uses_axiom` is `conditional` on `[Demo.big, Quot.sound, propext]`, with con-leche and con-ron `declined`.
  - `Demo.todo` is `incomplete`.
- **Polarity.** Decided on the trusted side, from type hashes (`proofs` and `disproofs` in
  `check_pair`). It is carried by `claim.polarity` into `theorems.polarity`.
- **Statement hash.** It is unchanged across the fix:
  - `Demo.add_comm'` has `statement_sha256` `82ad10207388a24d…`, the same as round 1's quoted `82ad1020…`;
  - the good pair has `c0cf29a022a9f342…` on both v4.33.1 and v4.36.0;
  - the old and r1 exporters write byte-identical exports of the statement fixtures: v4.33.1 `79230dc6ba199538…` (846,717 bytes) both, v4.36.0 `1d2369fbdb357415…` (867,185 bytes) both.
- **Record and log.** `record()` re-checks the seal and writes the verification, declarations,
  listing and log entry in one transaction with the job's completion. `verify-log`: "18 entries;
  every link and every stored attestation checks", and the head signature is valid.

The verdict side holds. The weak spot is the display side: the statement text that the trusted
side prints from the export can state a different proposition (COR2-01, COR2-03). That text is
the claim a reader sees (AGENTS.md principle 2).

## Findings

### COR2-01 High: the printer drops the parentheses of an arrow at the end of an operand

**Where.** `crates/qed-verify/src/pretty.rs:297-298`:

```rust
let binder = matches!(v, View::Binder | View::Exists(_));
let paren = v.prec() < prec && !(binder && tail);
```

A non-dependent `∀` is a `View::Binder` and is printed as `a → b` (`pretty.rs:524`).

**What is wrong.** At the end of an operand ("tail") a `∀`, `∃` or `fun` needs no parentheses,
because it extends to the right. An arrow does: `→` is `infixr:25`, so it binds more loosely than
`¬`, `∧`, `∨`, `=` and application. The printer treats the arrow as a binder, so the page shows a
different proposition from the one Lean checked. AGENTS.md says "QED shows exactly what Lean
checked". docs/verification.md says the text exists so that nothing "could otherwise make the text
say something the hashed type does not".

**Evidence.** I ran the unmodified statements test binary with a different `Stmt.lean` bound over
the fixture by bwrap. The worktree was not changed. Same output on v4.33.1 and v4.36.0:

| Lean source (what Lean checked) | QED's text | How Lean reads QED's text |
| --- | --- | --- |
| `¬(p → q)` | `¬p → q` | `(¬p) → q` |
| `P (True → False)` | `P True → False` | `(P True) → False` |
| `p ∧ (q → r)` | `p ∧ q → r` | `(p ∧ q) → r` |
| `¬(p → q) ∨ (¬p → q)` | `¬(p → q) ∨ ¬p → q` | `(¬(p → q) ∨ ¬p) → q` |
| `f q → f (q → q)` | `f q → f q → q` | `f q → (f q → q)` |

`p ↔ (q → r)` and `p ∨ ∀ n, n = n` print correctly. The 27 fixtures have no arrow inside a tail
operand, and mutation M7 (the arrow's left operand at 25 instead of 26, so `(p → q) → r` prints as
`p → q → r`) passes every test on both toolchains.

**Smallest fix.**
- In `at`, treat a binder that prints as an arrow as precedence 25 and not as a tail binder: compute "prints as an arrow" once (`arrow(…)`) and use it for `binder`.
- Add the five statements above to the fixtures, and `(p → q) → r`.

### COR2-02 High: re-verifying an older commit rolls every theorem back to it

**Where.**
- `crates/qed-core/src/db/record.rs:382-394` (`upsert_theorem`): `on conflict (project_id, name) do update set … latest_declaration_id = excluded…, latest_verification_id = excluded…, statement_sha256 = excluded.statement_sha256`. The update is unconditional.
- `crates/qed-worker/src/sweep.rs:89`: the daily sample takes any verified candidate, old commits included.

**What is wrong.** Before COR-10 no sweep ran, so this did not happen. Now every passing run
re-lists what it passed, whatever the age of its commit:
- the daily sample re-runs 20 random verified candidates (for example an old Mathlib release tag);
- an environment sweep re-runs every candidate of the toolchain, in any order.

So a theorem page, its API record and its DOI target move back to an older commit's statement,
declaration and build. They stay there until the newer commit happens to be re-run.

architecture.md calls a theorem "the stable page for a named result in a project, across builds".
ADR 0002 and the COR-13 fix assume that a changed statement stays changed. Here the DOI of the
superseded statement resolves to the page again, and a DOI of the newer statement would resolve to
a `/v/` page.

**Evidence.**
1. Commit `7c1b8a1` passed. Then `b3739ea`, which restates `Demo.add_comm'` as `b + a = a + b`, passed. All seven theorems pointed at `b3739ea`, and `add_comm'` had `statement_sha256` `4ada99c9efb1`. The DOI of the old statement (`82ad1020…`) answered 302 `/v/f8402b1f…`.
2. I queued one verify job `{"candidate": <7c1b8a1's candidate>}`. This is the exact shape the sample sweep queues: `verify:<c>:sweep-<job>:<digest>`, with no environment. `drain`: `"result":"pass","seq":18`.
3. After that run:

```
Demo.add_comm'  | verified | 82ad10207388 | ∀ (a b : Nat), a + b = b + a | 7c1b8a1bc623…
(all seven theorems now point at commit 7c1b8a1)
GET /api/v1/theorems/…/Demo.add_comm%27 -> statement "theorem Demo.add_comm' : ∀ (a b : Nat), a + b = b + a", commit 7c1b8a1…, doi 10.99999/qed.2612.abcde
GET /doi/10.99999/QED.2612.ABCDE -> 302 /t/local-demo-00ce8be2e5ea/Demo.add_comm%27
```

**Smallest fix.**
- In `upsert_theorem`, move a theorem to a new run only when that run's subject is the one the theorem rests on now, or a newer one. A newer one is one whose candidate was created later, or whose build commit is newer.
- A re-check of an older subject should only add to the run history.
- Mirror the take-back rule, which already requires the same subject, and add a `record()` test: pass c1, pass c2, pass c1 again, and the theorem still points at c2.

### COR2-03 Medium: a hypothesis pair is listed as `theorem X : Prop`

**Where.** `crates/qed-verify/src/pipeline.rs:1727-1730` (`pair_statement`). For a proof it prints `type_text(ce, target)`, the *type* of the target constant.

**What is wrong.** verification.md supports targets that are "a definition of a `Prop`". For
`def main : Prop := …` the type is `Prop`. So the page, the API `statement` and MCP say
`theorem QED.Statement.main : Prop`, and the page adds "QED checked this Lean statement". What
Lean checked is `QED.solution : QED.Statement.main`, that is `∀ n, n + 0 = n`. The record's
`statement_sha256` (`d5bb2ed8…`) is the solution's statement, so the text and the hash disagree.

**Evidence.** Pair `hyp-436` (challenge `def main : Prop := ∀ n : Nat, n + 0 = n`, solution
`theorem QED.solution : QED.Statement.main := fun _ => rfl`) passed with 6 of 6 counted kernels.

```
declarations: QED.solution | Prop | QedStatement | 2 | d5bb2ed890fd038f
GET /api/v1/theorems/corpus-h/QED.Statement.main -> "statement": "theorem QED.Statement.main : Prop", status verified, listed true
page: "Lean statement Copy theorem QED.Statement.main : Prop QED checked this Lean statement."
```

**Smallest fix.**
- When the target is a `def` or an `opaque`, print the solution theorem's type (`type_text(se, ci)`), or the definition's value when the solution states the value.
- Add a hypothesis pair to the attack or statement tests that checks the text.

### COR2-04 Medium: a lease that runs out on the last attempt leaves the candidate `queued`

**Where.** `crates/qed-core/src/db/jobs.rs:265-269` (`release_expired`):

```sql
candidates_left as (update candidates c set state = case when j.state = 'failed' then 'fault' else 'queued' end …
   from released r join jobs j on j.id = r.id …)
```

**What is wrong.** All sub-statements of one `WITH` see the same snapshot. So `jobs j` is the row
*before* `released` updated it: `j.state` is always `'running'`, never `'failed'`. On the last
attempt the job ends `failed` with nothing left to run, and the candidate is set to `queued` for
ever, shown as queued on the submission page. That is COR-06's own scenario, on the lease path.
integration.md (round 1 fixes table, COR-06 row) says "a released lease does the same", and the
doc comment says "or fail them after their last attempt". No test covers this path: the jobs
test's lease case has no candidate.

**Evidence.** A running verify job for `hyp-436` with `attempts = max_attempts = 5`, an expired
lease and a running run. Then `qed-worker drain` with every class parked, so only housekeeping
ran:

```
"released jobs whose lease ran out","released":1
job failed | 5 | 5 | the worker stopped renewing its lease | candidate_state queued | run abandoned
jobs queued or running for it: 0
```

**Smallest fix.**
- `released … returning id, state`, and take the state from `released` (`case when r.state = 'failed' …`).
- Add the case to `a_failed_job_leaves_a_recorded_state`.

### COR2-05 Medium: a taken-back theorem says its rejecting kernel accepted

**Where.** `crates/qed-core/src/read/theorems.rs:390-391`, and the same overlay at :44 and :456. The fields come from two different runs:
- `kernels = {run: v.kernels, declaration: d.kernels}`;
- `v` is `t.latest_verification_id`, which COR-01 now points at the failed run;
- `d` is still `t.latest_declaration_id`, the earlier pass's declaration.

`kernels::from_json` lets the declaration's map override the run's verdicts and sets `counts`.

**What is wrong.** On the API and MCP the record of a taken-back theorem says three things:
- `status: failed` and `verification.result: fail`;
- `kernel_verdicts` with every kernel `accepted`;
- `kernels_accepted` equal to `kernels`.

The kernel that rejected in the very verification the record names is shown as accepted.

**Evidence.**

```
GET /api/v1/theorems/local-demo-00ce8be2e5ea/Demo.add_comm%27   (after scenario A)
status failed, listed False, kernels 6, kernels_accepted 6, verification {"result": "fail", "id": "535adab7…"}
kernel_verdicts: Lean default accepted … lean4lean accepted … con-ron accepted
MCP get_theorem corpus/QED.Statement.main: status failed, verification result fail (log 8),
kernel_verdicts: Lean default accepted, lean4lean accepted; kernels 2, kernels_accepted 2
```

The failed run's step `kernel:lean4lean` is `rejected` (reason "kernel:lean4lean: the kernel
rejected it (exit 1)").

**Smallest fix.**
- When `t.status = 'failed'`, take the kernels from the failed verification alone. Its declaration has no judgement.
- Or keep `latest_declaration_id` and `latest_verification_id` from the same run, and give the failed run separately.
- Add a qed-web test for a taken-back theorem.

### COR2-06 Medium: a failure in another environment marks the candidate `failed`

**Where.**
- `crates/qed-core/src/db/record.rs:344-349`: the candidate's state is the result of its latest run, in any environment;
- `crates/qed-worker/src/sweep.rs:89`: the sample takes `state = 'verified'` only.

**What is wrong.** By design a run in another environment "changes no listing". It does change the
candidate, though:
- **Contradiction.** The submission record says `state: failed`, `finished: true`, reason "kernel:lean4lean: the kernel rejected it", next to `listed: [… status verified]`.
- **No more samples.** The daily sample takes verified candidates only. So after one environment sweep with a broken or stricter kernel, those listings are never re-checked again. docs/verification.md promises a daily sample of verified candidates, and AGENTS.md principle 3 makes re-verification automatic.

**Evidence.** Scenario C:
- the environment sweep `sweep:environment:v4.36.0-alt` queued 5 jobs;
- all 5 ended `fail`;
- the theorems stayed `verified` and `conditional`, pointing at `v4.36.0-core` passes;
- all six candidates ended `failed`.

```
GET /api/v1/submissions/dbd6cb9d-… (a submissions row for the demo candidate)
{"state": "failed", "reason": "kernel:lean4lean: the kernel rejected it (exit 1): ", "finished": true,
 "listed": [{"name": "Demo.add_comm'", "status": "verified"}, …]}
```

**Smallest fix.**
- Set the candidate's state only from runs in its own environment: the one `choose()` gives, or the one its listing rests on. Record other-environment results as runs only.
- Have the sample pick candidates that a listed theorem rests on.
- State both in docs/verification.md, "Re-verification".

### COR2-07 Low: v4.33.1 shows four advisory kernels where five ran

**Where.** `crates/qed-core/src/read/kernels.rs:118-131` (`find`) and `:147-151`. In the "Lean default" slot the counted `kernel:lean-4.33.1` hides the advisory `kernel:lean-default-4.36`. The hidden kernel is not appended either, because its name normalises to a known slot.

**What is wrong.** The API's `kernels_advisory`, the sentence "2 of 2 counted kernels accepted; 4
advisory kernels also ran" and the strip's "Advisory, not deciding: Lean paranoid, nanoda,
con-leche, con-ron" are wrong: five advisory kernels ran. The verdict of `lean-default-4.36`, which
can reject or fault on a v4.33.1 export, appears only on the run page. The test
`advisory_kernels_are_not_counted` asserts 4 for an input with five advisory entries.

**Evidence.**
- `verifications.kernels` of `good-433`: `lean-4.33.1` and `lean4lean-4.33.1` counted. Five `*-4.36` kernels and the comparator are advisory.
- The page says "4 advisory kernels also ran".

**Smallest fix.** Count advisory kernels from the run's steps, not from the six slots, and list the
hidden one.

### COR2-08 Low: a disproof names the challenge's module with the solution's line

**Where.** `crates/qed-verify/src/pipeline.rs:1629`: `module: spec.target_module`, with `line: st.line`, which comes from the solution's describe line for a disproof.

**Evidence.** The disproof page says "Source QedStatement.lean, line 2". `theorem QED.disproof` is
line 2 of `Proof.lean` (`QedSubmission`); line 2 of `Statement.lean` is the docstring of the
refuted claim.

**Smallest fix.** For a disproof, give the solution's module and file with its line, or no line.

### COR2-09 Low: the worker never reads `lean-toolchain`

**Where.**
- `crates/qed-worker/src/config.rs` `choose` and `verify.rs:100-113`: the toolchain comes only from provenance or `payload.toolchain`;
- `ingest/git_repo.rs`: `project_candidate` and `ReleaseTags` set neither.

**What is wrong.** docs/verification.md:443 says "A run chooses its environment by the candidate's
toolchain (`lean-toolchain`, or the toolchain its submission recorded)". Only the site reads
`lean-toolchain`. A `submit-project` without `--environment`, and every release-tag candidate of
`ingest-releases` (Mathlib's), is skipped unless `QED_DEFAULT_ENVIRONMENT` is set.

**Evidence.** `submit-project --local` of the demo (its `lean-toolchain` is v4.36.0, which an
environment serves), with no `--environment`, then `drain`: `skipped`, "QED could not tell which
Lean toolchain this needs; it checks leanprover/lean4:v4.33.1, leanprover/lean4:v4.36.0".

**Smallest fix.**
- Read `lean-toolchain` at the commit in `project_candidate` (raw URL, or `git show` for a local repository) and put it in `payload.toolchain`.
- Or correct the doc sentence.

### COR2-10 Low: doc claims that no longer hold

- **ADR 0003:22 and AGENTS.md ("Architecture"):** "The trusted side reads only exports, exit codes and hashes". The trusted side now also reads the describe lines, which choose the listed declarations and supply binder names and kinds, and three step logs. docs/verification.md was corrected; the ADR and AGENTS.md were not.
- **docs/verification.md:21-24:** "kinds, hashes, axioms, statement text … come from the export". Binder *kinds* in the text also come from the describe line (`pretty.rs` `binder_at`). The text can also differ from the export's meaning (COR2-01).
- **docs/architecture.md:63:** "ingest adapters on schedules". Nothing schedules ingest. The job loop claims `ingest` jobs (`app.rs:124`) and fails each one with "unknown job kind ingest" (`app.rs:162`).
- **docs/integration.md:**
  - the COR-06 row, "a released lease does the same" (COR2-04);
  - the `e4cfeae` row, "a pair shows the challenge's statement" (COR2-03);
  - :389, "this end-to-end run through the worker has not been repeated". It is stale since round 1: `good-436` passed through `drain` here.
- **docs/architecture.md:18:** "A theorem is listed when its latest verification passed". This is true of the latest *run*, which can be an older commit's (COR2-02).

### COR2-11 Low: `project_names` tests fail with the dev database's URL

**Where.** `crates/qed-worker/tests/project_names.rs:21`: `format!("{url}?options=…")`.

**What is wrong.** Since round 1 (SEC-02), `scripts/dev-db.sh` prints
`postgres://qed@localhost/qed_web?host=…&port=…`. The `?` this test adds makes the URL invalid, and
all four tests fail ("invalid digit found in string"). `qed_core::db::testdb` already handles a URL
with `?`.

**Evidence.** With a `?host=` URL: 0 of 4 pass. With `postgres://qed@%2Ftmp%2Fcor2%2Fpg:55495/qed_test`: 4 of 4 pass.

**Smallest fix.** Use the same `contains('?')` branch as `testdb::pool_at`.

### COR2-12 Low: `statements/find` by hash says it compared text

**Where.** `crates/qed-web/src/api.rs:2002`.

**What is wrong.** A query with `statement_sha256` and no match answers "No match. QED compared the
statement as text, so this does not mean it is unproved." No text was compared.

**Smallest fix.** Word the no-match answer by what was sent: a hash, or text.

## Tests and mutations

The worktree was never edited. Each mutant replaced one source file inside a private mount
namespace (`bwrap --ro-bind <mutant> <path>`), built in a separate target dir (`/tmp/cor2/mt`,
729 MB, deleted afterwards), so that no mutated artifact reached the shared target.

| Mutation | Logic | Tests run | Result |
| --- | --- | --- | --- |
| M1 `listing.rs` `counted_kernels`: drop `s.counts &&` | counting | qed-core lib, Postgres | caught: `counted_kernels_are_the_counted_steps_that_accepted` |
| M8 `kernels.rs` `tally`: count advisory accepted kernels | counting (surfaces) | qed-core lib | caught: `advisory_kernels_are_not_counted` |
| M2 `record.rs`: no take-back on `Fail` | listing on failure | qed-core lib | caught: `a_rejected_recheck_takes_the_listing_back_and_lists_nothing` |
| M3 `record.rs`: take back on any non-pass (faults too) | listing on failure | qed-core lib | caught (same test) |
| M4 `record.rs`: take back in any environment | listing on failure | qed-core lib | caught (same test) |
| M5 `analysis.rs` `check_pair`: swap `proof` and `disproof` | polarity | attacks `disproof_is_recognised`, `good_proof_passes_with_every_counted_kernel` (v4.36.0) | caught by both |
| M6 `pretty.rs`: `HSub` right-associative | statement printing | statements fixture (v4.36.0) | caught: `a - (b - c)` printed `a - b - c` |
| M7 `pretty.rs`: arrow's left operand at 25 | statement printing | statements fixture, v4.36.0 and v4.33.1; qed-verify lib | **survives**: `(p → q) → r` would print `p → q → r` |
| M9 `pretty.rs`: `HPow` left-associative | statement printing | statements fixture (v4.36.0); qed-verify lib | **survives**: `(a ^ b) ^ c` would print `a ^ b ^ c` |

M7 and M9 change the meaning of the printed statement and no test notices. COR2-01's fix should
add fixtures that kill both.

## Commands run

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse HEAD origin/integration` (start and end) | both `bcc6ea0` |
| `cargo build --locked -p qed-web -p qed-worker -p qed-verify` (shared target) | ok, 5m44s |
| `qed-worker migrate` twice on a fresh database | 11 migrations (1–4, 101–105, 201, 202); second run a no-op |
| `submit-project` (demo; private copy); 4 pairs by SQL; `drain` | 6 runs `pass`; the demo without `--environment` `skipped` (COR2-09) |
| `serve` with every class parked; then `drain` with only `S` | 3 sweep jobs queued; the environment sweeps enqueued 0 each, the sample 3 |
| Scenarios A–E (rejecting lean4lean, the alt environment, a new commit) | as in the table above |
| `release_expired` on a last attempt (COR2-04) | job `failed`, candidate `queued` |
| `insert … _sqlx_migrations (203 …)`; `qed-worker migrate` | "migrated", exit 0 |
| `submit-project` unchanged and changed payload | "enqueued 0" and "enqueued 1" |
| qed-web with `QED_BASE_URL=https://qed.so`, no `QED_PISA_URL`: `/api/v1/check`, MCP `check_lean` | 503 `not_available`; `isError: true` |
| `qed-worker sign-head`; `verify-log` | "18 entries; every link and every stored attestation checks"; signature valid |
| `cargo test --locked -p qed-core -p qed-verify --no-run`, then the binaries | qed-core lib 80 pass (Postgres 16); qed-verify lib 33 pass |
| statements test, `QED_TEST_ENV` = r1 v4.33.1 and v4.36.0 (cwd `crates/qed-verify`) | 1 of 1 on both |
| attack corpus, `QED_TEST_ENV` = r1 v4.33.1, `--test-threads=1` | 53 of 53 in 268 s |
| `cargo test --locked -p qed-worker` (Postgres 16) | lib 31 pass; `project_names` 0 of 4 with a `?host=` URL, 4 of 4 with a URL without `?` (COR2-11) |
| old and r1 `qed-export` on the statement fixtures, both toolchains | byte-identical exports |
| the statements binary with an alternative `Stmt.lean` bound over the fixture (COR2-01) | as quoted |
| 9 mutants | 7 caught, 2 survive |

Not run:
- **qed-web, qed-doi and qed-review test suites.** Their target is about 4.5 GB, the disk had 4.6–6.8 GB free, and the experience lens covers them.
- **The attack corpus on v4.36.0.** Round 1 ran it, and the lead's checks list it at `1757249`.
- **clippy, fmt and `cargo deny`.**
- **The Kubernetes executor.**

Clean-up: qed-web stopped by PID; Postgres stopped with `pg_ctl`. `/tmp/cor2`, its mutation
target and `/var/tmp/cor2-work` are deleted.

not clean
