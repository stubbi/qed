# Round 3, lens: QED as an agent's tool, stubbi/qed PR #30

Reviewer: AGT3, a fresh agent, 3 Dec 2026. Head under review: `b1165bc` (`b1165bc3e76454726594177a93d5fc582ac812ce`). `git fetch origin` before and after the review: `origin/integration` is still `b1165bc`. CI run 47022373329 on this head: `rust`, `pipeline`, `image (web)` and `image (worker)` all ended `success`.

Verdict: not clean (1 High, 1 Medium, 6 Low).

## Method

- Built `qed-web` and `qed-worker` in the shared target (2 min 35 s, mostly waiting on the lock). Hard links in `/tmp/agt3/bin`.
- Ran my own Postgres 16 on a Unix socket (port 55451), with qed-web on 127.0.0.1:8451. For the checker test only, a second qed-web ran on 8452 with `QED_PISA_URL=http://127.0.0.1:1`.
- Seeded data, with the local executor, `envs-r1` and the `qed-export-*-r1` builds:
  - the demo project (v4.36.0): 5 verified, `Demo.uses_axiom` conditional, `Demo.todo` incomplete;
  - a private copy `hiddenlab` with `Demo.secret_hidden_lemma`, set private before the drain;
  - `agentcases`, my own project of 10 theorems for this lens. It includes a negation proved inside a project (`Agt.not_all_zero : ¬∀ n : Nat, n = 0`), `Agt.k_comb : p → q → p`, `Agt.mp' : (p → q) → p → q`, and a `native_decide` theorem;
  - `faulty`, which commits `Flt/Basic.olean`, and `shadow`, whose library root is `Std`. These test the ADR 0005 refusals;
  - `rechk`: it passed, then was run again in the same environment id with `lean-default` set to `/bin/false`, and failed;
  - four pairs in the engine's format: a proof, two disproofs (`Corpus.all_zero`, `Corpus.reverse_self`) and a v4.33.1 proof;
  - `sign-head`, then `verify-log`: "12 entries; every link and every stored attestation checks", signature valid.
- I linked submissions to four candidates by SQL and followed them over MCP as an agent would (`follow.py`). Each poll called `get_submission`. While a run was under way, it also called `get_verification(running.id)` and `get_step_log` on the newest step.
- Every call is recorded with its status, latency, size and answer: 409 calls, 291 MCP and 118 REST. The scratch file was `/tmp/agt3/calls.jsonl`; a copy is at `pr30/round3-agents-calls.jsonl`.
- Cleanup is done: both qed-web processes and Postgres are stopped, and `/tmp/agt3` and `/var/tmp/agt3-work` are removed.

## Round 2 findings in this lens, at `b1165bc`

| Finding | State |
| --- | --- |
| AGT2-1 | Fixed. All 11 round 2 inputs answer "Probably" with the right theorem, over MCP and REST alike: the source line, binders before the colon, `ℕ`, `∀ a b : Nat`, `∃ n : Nat, n > 5`, `p ∨ ¬p`, `n * 1 = n`, `l.reverse.reverse`. `lemma`, `example`, `@[simp] … := by simp` and `{n : Nat}` also match. New problems with shapes: AGT3-1 (false matches), AGT3-5 (untyped `∀`) |
| AGT2-2 | Fixed. The skill explains `polarity` and has a disproof report. The MCP instructions and the `search_theorems`, `get_theorem` and `find_statement` descriptions name it. `summary` reads "QED verified a disproof of Corpus.all_zero on 3 Dec 2026. Its statement is the negation of …" |
| AGT2-3 | Fixed. `Rechk.mul_comm'` after the failed re-check: `status failed` and `kernels_accepted 0`. Lean default is `rejected` and the other five are `not_run`. The record has `verification.result fail` with `finished_at 03:02:24Z`, and `last_verified_at` is the earlier pass, as documented |
| AGT2-4 | Fixed. Without a checker, `tools/list` has 16 tools and no `check_lean`. Search has no `similar_in_meaning`. `/api.md` marks `POST /api/v1/check` as not available, and `/llms.txt` says "by Lean name or words". A `check_lean` call answers `not_available` with a next step. With `QED_PISA_URL` set, the list has 17 tools and search sends `similar_in_meaning` |
| AGT2-5 | Fixed. While a run was under way, `get_submission` gave `running.id`. `get_verification` answered `result: running`, `sealed: false` and `poll_after_seconds: 15`, with steps growing to 11. `get_step_log` read every step, including the running one. In about 140 polls: no gap, no error, and no `state: running` without `running`. Once sealed, the run id answers with its verification. Remaining detail: AGT3-3 |
| AGT2-6 | Fixed. Three spellings of `l.reverse = l` list `Corpus.reverse_self` in `disproved` with `polarity: disproof` ("Probably disproved"). `∀ n : Nat, n = 0` lists the pair and the project theorem `Agt.not_all_zero`. `¬ ∀ a b : Nat, a + b = b + a` lists `Demo.add_comm'` |
| AGT2-8 | Fixed. The v4.33.1 pair has 7 kernel verdicts, `kernels_advisory: 5`, and "Lean default 4.36" listed separately. `environment.json` lists 7 kernels with versions |
| AGT2-9 | Fixed. A hash miss answers "No match. QED lists no verified theorem with this hash." |
| AGT2-7, AGT2-10, AGT2-11, AGT2-12 | Still as described in `lows.md`. Not raised again |

## Findings

### AGT3-1. High. "Has this been proved already?" answers "Probably" for an unprovable statement, because the shape drops the brackets around an implication premise

Where:
- `crates/qed-core/src/read/statement.rs:376`: `b.ty = unwrap(…)` strips the brackets from every binder type.
- `statement.rs:395`: an unused binder is written as `format!("{ty} →")`, with no brackets.
- So a premise `(p → q)` and two premises `p`, `q` give the same string.
- This is the new shape index (`d2b9ad8`, migration 0106). `different_statements_keep_different_shapes` has no arrow case.

Evidence. Stored: `Agt.k_comb : ∀ (p q : Prop), p → q → p`. MCP `find_statement` gives the following; REST `GET /api/v1/statements/find` gives the same answers:

| Input | Answer |
| --- | --- |
| `theorem t (p q : Prop) : p → q → p` | Probably, `Agt.k_comb`, `same_statement` (correct) |
| `theorem t (p q : Prop) : (p → q) → p` | **Probably**, `Agt.k_comb`, `same_statement` |
| `theorem t (p q : Prop) (h : p → q) : p` | **Probably**, `Agt.k_comb`, `same_statement` |

- `(p → q) → p` is not provable: with `p := False` and `q := True` it is false.
- QED answers "Probably. QED has verified a theorem whose statement is the same once the theorem name, the names of bound variables and spellings such as Nat for ℕ are set aside."
- The skill says to "compare the type hash" before relying on "Probably". An agent cannot compute a type hash for its own text, so in practice it relies on the answer.
- The same root cause matches `p ↔ q → r` with `(p ↔ q) → r`, and `∃ x, P x → Q` with `(∃ x, P x) → Q`. `top_level` (`statement.rs:273`) counts brackets but not binder scope. I reasoned these two through the code; I did not run them.

Impact:
- The first workflow the skill sends agents to says an unprovable statement is probably verified.
- This breaks principle 1, "Only what we verified", on the API and MCP surface.
- A miss only costs compute. This false match lets an agent cite QED for a false claim.

Smallest fix:
- When a binder type becomes a premise, keep brackets around a type that holds a top-level `→`, `↔` or a binder. A simpler rule: bracket every type that is more than one token.
- Treat `∀`, `∃`, `fun` and `λ` bodies as scopes in `top_level`.
- Add `(p → q) → p` against `p → q → p` and `(h : p → q) : r` against `(hp : p) (hq : q) : r` to `different_statements_keep_different_shapes`.
- Raise `shapes::VERSION` so that stored rows are computed again.

### AGT3-2. Medium. A submission reports `finished: true` while QED has already queued the run again; it also gives a queue position and adds more runs afterwards

Where:
- `crates/qed-core/src/db/record.rs:360-376` sets the candidate to `fault`.
- `crates/qed-core/src/db/jobs.rs:162` (`retry_fault`) queues the job again while attempts remain: up to 5 attempts, with backoff.
- `crates/qed-web/src/api.rs:1698-1701` counts `fault` as finished, and `api.rs:1693` reads the queue position anyway.
- `responses.rs:588` says `finished` means "True once QED has a result; stop polling then", and `responses.rs:590` says `queue_position` is "Its place in the queue while it waits".
- `skill/qed/SKILL.md:58` tells agents to poll until `finished` is true.

Evidence (MCP `get_submission`):

| Submission | `state` | `finished` | `queue_position` | `poll_after_seconds` | `runs` |
| --- | --- | --- | --- | --- | --- |
| `faulty`, after the first fault | `fault` | true | 4 | null | 1 |
| `faulty`, 3.5 minutes later | `fault` | true | 1 | null | 2 (two sealed `fault` runs) |
| `shadow` (`Std` root), after a 5-minute drain | `fault` | true | 1 | null | 4 |

- The `jobs` row was still `queued`, at attempts 2, 3 and then 4, with `run_after` in the future.
- Each attempt seals a new verification and log entry.
- A fault is "no verdict", and the retry exists for faults that can pass on another attempt, such as a time-out or a lost network. In those cases an agent that followed the skill has already stopped. It reports a fault while QED may list the theorems a few minutes later.
- The answer also contradicts itself: it says finished, and in the queue at place 1.

Smallest fix:
- In `submission_json`, report `finished: false`, with `poll_after_seconds`, while a job for the candidate is queued or running.
- Or leave the candidate `queued` with "tried again: …", as `LEFT_BEHIND` already does for failed attempts, until the last attempt.
- Say in the skill and in `docs/api.md` that QED tries a fault again.
- Add a test that faults a run once and expects `finished: false`.

### AGT3-3. Low. A run under way says every kernel did `not_run` while its kernel steps pass

`unsealed_run` (`crates/qed-core/src/read/verifications.rs`) selects `'[]'::jsonb as kernels`, so `get_verification` lists each configured kernel as `not_run`.

Evidence: run `3feb7b87…`, `result: running`. Steps 5, 6 and 7 (`kernel:lean-default`, `kernel:lean-paranoid`, `kernel:nanoda`) were `passed`, yet `kernels` gave all six as `not_run`.

An agent that follows a run reads that no kernel has run.

Fix: leave `kernels` empty for an unsealed run, or mark them `pending`, or derive them from the kernel steps. Say so in the `result: running` description.

### AGT3-4. Low. After a module-check fault, no step failed: the step named in the reason is `passed`

The ADR 0005 scan runs after `fetch:source`, outside the step. Evidence for run `a87b7fd2…`:
- `reason`: "fetch:source: Flt/Basic.olean is a compiled Lean module … Remove it from the repository (and add /.lake to .gitignore)".
- `steps`: `fetch:source` is `passed`, steps 2 to 10 are `skipped`, and `seal` is `passed`.
- `get_step_log` for step 1 shows only the git commands.

`SKILL.md` step 3 says "read `steps`. Call `get_step_log` for the failing step's output". There is none. The reason is clear and has a next step, but it is only in `reason`.

Fix: mark the named step `fault`, or add a step for the scan. Or have the skill say to read `reason` first.

### AGT3-5. Low. `∀` binders without a type never match

`theorem t : ∀ n, n + 0 = n`, `theorem t : ∀ a b, a + b = b + a` and `theorem t : ∀ n, n + 1 ≠ 0` all answer "No match". Each is stored as `∀ (n : Nat), …`. The shape writes a binder without a type as `_` (`statement.rs`, `shape_of`).

This is a miss, which the answer says is possible. The round 2 fix list says `∃ n` and `∃ n : T` are handled; `∀ n` is not.

Fix: give the stored and the input binder the same placeholder when the input has no type, or compare `_` as a wildcard in a second lookup.

### AGT3-6. Low. The `find_statement` note says every `disproved` item states a `¬`, but a proof of the statement is listed too

`api.rs:2130`: "disproved lists theorems that state the negation of this statement … their polarity is disproof for a pair, and their statement starts with ¬".

Evidence: `theorem t : ¬ ∀ n : Nat, n + 0 = n` lists `Corpus.add_zero_right`, with `polarity: proof` and the statement `∀ (n : Nat), n + 0 = n`. The answer also says "a theorem that states the negation of this statement".

The behaviour is right. `responses.rs` ("or whose statement this one negates") describes it correctly; the note and the answer do not.

Fix: add "or a theorem whose statement this one negates" to the note and to the answer.

### AGT3-7. Low. The MCP error example in `docs/mcp.md` shows the REST `next`

`docs/mcp.md:120` shows `"next":"Search with GET /api/v1/theorems?q=Nat.no_such…"`. Over MCP, the same call answers `next`: "Did you mean Demo.add_comm'? Call search_theorems with query "Nat.no_such"", with `did_you_mean`. The page says its examples were run.

Fix: run the example again. Or check the MCP examples the way `tests/openapi.rs` checks `docs/api.md`.

### AGT3-8. Low. An incomplete theorem that QED never listed has `last_verified_at`

The new description (`responses.rs:276`) says `last_verified_at` is "When a run last listed it (verified or conditional)".

Evidence: `get_theorem` on `Demo.todo` gives `status: incomplete`, `listed: false`, `first_verified_at: null` and `last_verified_at: 2026-12-03T02:56:47Z`.

An agent that reports "last verified on 3 Dec" for an incomplete theorem says something false.

Fix: leave it null for a theorem that was never listed, or describe it as "the last run that checked it".

## What holds

- **Privacy.** I checked 46 site and REST reads, 13 MCP tool calls, `resources/list` and `resources/read`:
  - None leaked the private project, theorem, run, verification or submission, including while the private run was under way. Its `runs.visibility` is `private`, and `get_verification` on its run id answers `not_found`.
  - The only matches were 404 messages that echo the requested id, and the private entry's attestation hash in the log. The chain needs that hash, and the entry is marked private.
  - A lookup of the private statement by hash and by type hash answers "No match".
  - The private theorem's badge says "not verified".
- **Schemas.** All recorded answers fit their schemas, with no undeclared field:
  - REST: 33 operation and status pairs fit `/api/openapi.json`;
  - MCP: the answers of every tool I called fit its `outputSchema`, including running-run answers and `disproved`.
- **Errors.** Every error has a code, a message and a next step. MCP errors give MCP next steps. `did_you_mean` names theorems and projects. The ADR 0005 refusals tell the author what to change:
  - "Remove it from the repository (and add /.lake to .gitignore)";
  - "Rename the module, or use the environment's revision of the package".
- **Records.** `summary` is right for:
  - proofs, the two disproofs and conditional theorems (`Demo.big`, and the `native_decide` auxiliary axiom);
  - unlisted records ("QED does not list Demo.todo: its status is incomplete.").
- **Citing.** The resource markdown carries BibTeX. The disproof's title is "Disproof of Corpus.all_zero".
- **Latency** (debug build, 21 listed theorems):

  | Call | Median | Maximum | Median size |
  | --- | --- | --- | --- |
  | `find_statement` | 26 ms | 237 ms | |
  | `get_submission` | 51 ms | 512 ms | |
  | `get_verification` | 68 ms | 144 ms | 18 kB |
  | `get_theorem` | 59 ms | 121 ms | 8.5 kB |
  | REST GET | 8 ms | 84 ms | |
  | `tools/list` | | | 74.5 kB (round 2: 68 kB) |

## Parity

No new gap. The site, REST and MCP agree on "Already proved?", `disproved`, running runs and taken-back records. These gaps remain, as in `lows.md` and round 2:
- the meaning of each extra axiom, which the page shows and the API does not (UX2-7);
- one source (`/api/v1/sources/{id}`), a DOI lookup, and witness POSTs, which are REST only.

## Not checked

- A GitHub repository end to end: no Mathlib downloads were allowed.
- A real PISA server; I only tested an unreachable one.
- The Kubernetes executor.
- A real MCP client.
- Rate limits.

## Commands and results

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse origin/integration` | `b1165bc`, before and after |
| `gh api repos/stubbi/qed/actions/runs/47022373329/jobs` | all four jobs `success` |
| `cargo build --locked -p qed-web -p qed-worker` (shared target, env as in the brief) | exit 0, 2 min 35 s |
| `initdb`; `pg_ctl start` (socket only, port 55451); `qed-worker migrate` | migrated |
| `qed-worker submit-project --local` ×5, plus `shadow`; `update … visibility='private'` ×2 | enqueued 1 each |
| 4 pair candidates and jobs by SQL; `qed-worker drain` with `follow.py` running | 9 recorded (8 pass, 1 fault, 1 private pass); 140 follow observations |
| re-check job for `rechk`; `QED_ENVIRONMENTS=envs-broken qed-worker drain` | `fail`, seq 11; `Rechk.mul_comm'` `failed` |
| `qed-worker sign-head`; `qed-worker verify-log` | signed seq 12; "12 entries; every link and every stored attestation checks"; signature valid, in the chain |
| MCP `initialize`, `tools/list` | `2026.12.30245+b1165bc`; 16 tools, no `check_lean` |
| `fs.py` (find_statement, 54 inputs over MCP and REST) | AGT2-1, AGT2-6, AGT2-9 fixed; AGT3-1, AGT3-5, AGT3-6 |
| `get_theorem`, `search_theorems`, `resources/*`, `get_run_file`, v4.33.1 pair | AGT2-2, AGT2-3, AGT2-8 fixed; AGT3-8 |
| `get_submission`, `get_verification`, `get_step_log` on fault runs | AGT3-2, AGT3-4 |
| `rest_sweep.py`; `validate.py` | 33 REST pairs fit the OpenAPI document; MCP answers fit their output schemas |
| `sweep.py` (privacy) | no leak |
| qed-web with `QED_PISA_URL=http://127.0.0.1:1` on 8452 | 17 tools with `check_lean`; search sends `similar_in_meaning: []`; `check_lean` answers `unavailable` with a next step |
| cleanup: kill qed-web ×2, `pg_ctl stop`, `rm -rf /tmp/agt3 /var/tmp/agt3-work` | done |

not clean
