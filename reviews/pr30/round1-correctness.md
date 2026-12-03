# PR #30 round 1: correctness and the trust boundary (COR)

Reviewer lens: correctness against the docs and ADRs, and the second independent review of the
trust boundary. Head reviewed: `60bb558`. `git fetch origin` showed that `origin/integration` is
still `60bb558`.

Setup:
- a scratch worktree at `/tmp/cor/src` (now removed);
- Postgres 16 on 127.0.0.1:55449 (now stopped and deleted);
- qed-web on 127.0.0.1:8427;
- the shared target dir `/home/claude/qed-web/target`.

The end-to-end data followed `docs/integration.md`:
- `qed-worker migrate`;
- the demo project (`/home/claude/qed-tools/projects/demo`, v4.36.0), and a renamed copy marked private by SQL;
- the corpus's good pair on `v4.36.0-core` and on `v4.33.1-core`;
- `drain` with the local executor in bubblewrap;
- `sign-head` and `verify-log`.

## Summary

| ID | Severity | Title |
| --- | --- | --- |
| COR-01 | High | A re-verification that a counted kernel rejects leaves the theorem verified, listed and badged |
| COR-02 | High | Submitted repositories never get an environment: every site, API and MCP submission ends `skipped` |
| COR-03 | High | In production, `check_lean` and `POST /api/v1/check` say `ok: true`, `status: proved` for `1 = 2` (fake PISA) |
| COR-04 | High | Rolling back a release that added a migration stops the worker from starting |
| COR-05 | Medium | A candidate whose payload changed is never run again and stays `queued` for ever |
| COR-06 | Medium | An error after the pipeline leaves the run and the candidate `running` for ever |
| COR-07 | Medium | API and MCP count advisory kernels: "6 of 6 kernels accepted" for a v4.33.1 run with 2 counted |
| COR-08 | Medium | Pair theorems: empty Lean statement, wrong module, and only the latest run in their history |
| COR-09 | Medium | The OpenAPI document is hand-written and has drifted from the responses |
| COR-10 | Medium | Re-verification never runs: nothing creates sweep jobs, and the sweep does not do what the docs say |
| COR-11 | Medium | Which declarations a project lists comes from the untrusted `--describe` output |
| COR-12 | Medium | The listing paths of `record()` and `counted_kernels` have no test; 2 of 3 mutations survive |
| COR-13 | Medium | A DOI keeps redirecting to its theorem after the statement changed (ADR 0002), latent while DOIs are off |
| COR-14 | Low | docs/verification.md misstates the trust boundary in three places |
| COR-15 | Low | The listing's `family` defaults to the kernel's name (fails open), and the profiles are not in the repo |
| COR-16 | Low | SHA-256 commits (64 hex) are accepted by the site and always fault at fetch |
| COR-17 | Low | Small doc and spec drifts: `/api/v1/version` missing from OpenAPI, "compile-time checked queries" |

Most of what I was asked to check holds:
- **Listing policy:** `listing::judge`, statuses, the con kernels declining conditional theorems and `first_verified_at` work as specified, end to end.
- **Pipeline:** the comparator fix and both kernel profiles work.
- **Visibility and log:** private records appear nowhere public, and the log and head verify.
- **Migrations and identity:** migrations apply in order and twice, 0001 keeps main's checksum, and the summary views are public-only.
- **API errors:** the error envelope and the 400s for unknown parameters are right, and pagination is complete.
- **Trust features:** DOIs and reviews are off by default, and the DOI wiring follows ADR 0002.

The details are under "What holds".

## Findings

### COR-01 High: a rejected re-verification leaves the theorem verified, listed and badged

**Where:**
- `crates/qed-core/src/db/record.rs:250` and `:272`: only a passing run judges declarations or touches `theorems`;
- `web/templates/theorem.html:187`;
- `docs/architecture.md:18`.

**What is wrong.** When a later QED run of the *same subject* is rejected by a counted kernel, the theorem keeps:
- `status = verified` and `listed = true`;
- its badge, its sitemap entry and its "Already proved? Yes" answer.

The page says otherwise in two places:
- the template says "The badge shows the theorem's current status and changes if a later run stops passing";
- architecture.md says "A theorem is listed when its latest verification passed".

The run table even labels the older passing run "latest". For a pair, the failed run does not appear on the theorem page at all (see COR-08).

**Evidence.** I re-ran the demo project and the v4.36.0 pair at the same commit, in the same environment id. The only change: lean4lean's argv in the environment file became `/bin/sh -c 'echo …; exit 1'`, which stands for a kernel that now rejects. Both runs were recorded `fail` (log entries 5 and 6), and the candidates are `failed`.

```
$ curl /api/v1/theorems/local-demo-88b4ab498ce4/Demo.add_comm%27
status verified, listed True, last_verified_at 2026-12-02T20:42:01Z,
runs [('fail','2026-12-02T20:47:44Z','v4.36.0-core'), ('pass','2026-12-02T20:42:01Z','v4.36.0-core')]
$ curl /badge/local-demo-88b4ab498ce4/Demo.add_comm%27.svg   -> aria-label="QED: verified"
$ MCP find_statement {statement_sha256: 82ad1020…}             -> "Yes. QED has verified a theorem with exactly this statement"
Page: "Verification runs 2 recorded | Failed 2026-12-02 20:47 … | Passed latest 2026-12-02 20:42 …", "Record Status Verified"
```

**Smallest fix.** In `record()`, when a run of the same subject fails (`Fail`, not `Fault`), update the theorems that run covers:
- set `status = 'failed'` and point `latest_verification_id` at the failed run;
- the same subject means the same build commit and environment for a project, or the same candidate for a pair;
- `failed` is already allowed by the check constraint and is not in `LISTED`.

Add a `record()` test for it. Alternatively, if keeping the old status is intended, change the badge sentence and architecture.md, and show the newer rejection in the page's lead. That would be a policy change that needs an ADR.

### COR-02 High: submitted repositories never get an environment

**Where:**
- `crates/qed-worker/src/config.rs:171-189` (`choose`);
- `crates/qed-web/src/submit.rs`, which inserts candidates with no `environment` and no provenance row;
- `crates/qed-worker/src/verify.rs:102-113`.

**What is wrong.** `choose` picks an environment from the following, and nothing else:
1. `payload.environment`;
2. a provenance `toolchain`, and then only environments with no packages;
3. `QED_DEFAULT_ENVIRONMENT`.

A site, API or MCP submission has none of these. The repository's `lean-toolchain` is only read after the environment is chosen (fetch step), so it never informs the choice. `stubbi/cloud` `qed-held` `deploy/apps/qed/worker.yaml` sets no `QED_DEFAULT_ENVIRONMENT`.

So every submission is `skipped`. The reason it records tells the user nothing: "no environment here can check it (toolchain None)". With a default set, every repository whose toolchain differs faults at fetch five times with backoff.

This is separate from "What remains" item 5, which says only that the environment files are absent. `docs/integration.md` says "A submitted repository now gets the worker's formats and a project of its own".

**Evidence.**

```
$ curl -X POST /api/v1/submissions -d '{"kind":"repository","repository":"https://github.com/example-owner/lean-demo","commit":"0123…4567"}'
{"state":"queued", …}
$ qed-worker drain; curl /api/v1/submissions/c1815d31-…
{"state":"skipped","reason":"no environment here can check it (toolchain None)","finished":true, …}
```

**Smallest fix.** Choose the environment from the repository's `lean-toolchain` at the commit. For example:
- split `fetch:source` from the rest;
- record the toolchain;
- requeue with `payload.environment` set to the matching environment, or end `skipped` with a reason that names the supported toolchains.

Until then, refuse such submissions at the API with `not_supported`, a message and a next step.

### COR-03 High: in production, `check_lean` says a false theorem is proved

**Where:**
- `crates/qed-web/src/pisa.rs:303` (`None => Arc::new(FakePisa::new(names))`);
- `crates/qed-web/src/main.rs:45-53`.

**What is wrong.** PISA is not deployed at launch (`docs/verification.md` "PISA"), and cloud sets no `QED_PISA_URL`. qed-web then serves the fake checker, and there is no production guard of the kind that already exists for fixtures and the development log key.

`POST /api/v1/check` and MCP `check_lean` therefore answer `ok: true` and `status: proved` for a theorem that is false. The answer adds a note, "PISA checked this file", which is false too. A `fake` string is present, but an agent that reads `ok` or `status` is misled.

**Evidence.**

```
$ curl -X POST /api/v1/check -d '{"code":"theorem false_thing : 1 = 2 := rfl"}'
{'ok': True, 'reasons': [], 'declarations': [{'name': 'false_thing', 'status': 'proved', …}],
 'note': 'PISA checked this file. …', 'fake': '… Lean did not run.', 'version': 'fake-pisa'}
MCP tools/call check_lean, same code: "ok":true, "status":"proved"
```

**Smallest fix.** When `cfg.production` holds and `QED_PISA_URL` is unset:
- answer `/api/v1/check` and `check_lean` with an error such as `503 not_available`, with a message and a next step;
- leave `check_lean` out of `tools/list`;
- add a test with `QED_BASE_URL=https://qed.so`.

### COR-04 High: rolling back a release with a migration stops the worker

**Where:**
- `crates/qed-core/src/db/mod.rs:36-39`: `sqlx::migrate!(…).run(pool)` with sqlx's default `ignore_missing = false`;
- `crates/qed-worker/src/main.rs:164-168`: `serve` migrates before it takes jobs;
- `docs/deployment.md:50`.

**What is wrong.** deployment.md says "Migrations are additive, so the previous release runs against the newer schema". It recommends reverting the pin in `stubbi/cloud` as the fast rollback.

An older worker binary refuses to start against a database that has a migration it does not know. Each rollback route ends with the worker down:
- reverting this PR in qed removes its 0002–0202 files;
- reverting the pin in cloud runs a binary that lacks them.

The worker stops, and verification stops with it.

**Evidence.** On a fresh database migrated by this head, I added a row as a later release would:

```
$ psql -c "insert into _sqlx_migrations (version, description, success, checksum, execution_time) values (203, 'a later release', true, '\x00', 1)"
$ qed-worker migrate
Error: migration 203 was previously applied but is missing in the resolved migrations   (exit 1)
```

`serve` calls the same function first.

**Smallest fix.** Build the migrator with `set_ignore_missing(true)`, in `qed_core::db::migrate`. Add a test that a database with an extra later row still starts.

### COR-05 Medium: a changed candidate is never run again and stays `queued`

**Where:**
- `crates/qed-worker/src/sweep.rs:25`: the key is `verify:{c}:{sweep}`;
- `crates/qed-core/src/db/jobs.rs:51-75`: `on conflict … do nothing` returns the old job;
- `crates/qed-worker/src/main.rs:368,521`: the key tags are fixed, `submit` and `ingest`.

**What is wrong.** `upsert_candidate` resets a candidate whose payload changed to `new`. That happens when a catalogue statement is edited, an environment changes, or a submission is repeated with another `--environment`. The new verify job gets the same idempotency key as the finished one, so no job is inserted.

`enqueue_verify` still sets the candidate to `queued` and counts it as enqueued. Nothing will ever run it. This breaks "every failure ends in a recorded state", and the changed statement is never verified.

**Evidence.**

```
$ qed-worker submit-project --source-id demo --repo /tmp/cor/projects/demo --commit 7c1b8a1… --local --environment v4.33.1-core
enqueued 1
candidates: queued | v4.33.1-core;  jobs for it: verify:752425a0-…:submit done, …:reverify-1 done (no new job)
$ qed-worker drain   -> 0 runs recorded; candidate still queued; 0 jobs queued or running
```

**Smallest fix.**
- Put the payload's digest in the key, for example `verify:{c}:{sweep}:{first 12 hex of sha256(payload)}`.
- Set `queued` only when `enqueue` inserted a row, and count only those.

### COR-06 Medium: an error after the pipeline leaves the run and the candidate `running`

**Where:**
- `crates/qed-worker/src/verify.rs:126` sets the candidate to `running`;
- `crates/qed-worker/src/verify.rs:214` and `:217-218` (`blobs.put`, `pool.begin`, `record`) return `Err` without `runs::abandon`, and the candidate is not updated;
- the `Err` paths before the pipeline (spec parse, `create_run`, `create_dir_all`) do the same;
- `crates/qed-core/src/db/jobs.rs`: `fail` and `release_expired` update only `jobs`.

**What is wrong.** When the last attempt ends in `failed` (or `release_expired` fails the job), two rows stay `running` for ever:
- the `runs` row, shown as a live run on `/v/{id}`;
- the candidate, shown on the submission page.

**Evidence.** A pair candidate with `max_attempts = 1`, run with `QED_BLOB_DIR` pointing under a regular file so that the attestation write fails:

```
"job failed","error":"Not a directory (os error 20)"
candidate.state | run.state | job.state | attempts  ->  running | running | failed | 1
GET /v/ac9b1604-…  -> "Run ac9b1604: Running … 1 of 14 steps passed"
```

**Smallest fix.**
- In `verify::run`, abandon the run on every `Err` after `create_run`; a guard or a wrapper does it.
- In `jobs::fail`'s final branch and in `release_expired`, set the candidate to `fault` with the error.

### COR-07 Medium: API and MCP count advisory kernels as accepted

**Where:**
- `crates/qed-web/src/api.rs:790`: `kernel_verdicts` has no `counts` field;
- `crates/qed-web/src/api.rs:620-623` and `:735`: `kernels_accepted` comes from `kernels::summary`, which counts every slot.

**What is wrong.** On v4.33.1 only `lean-4.33.1` and `lean4lean-4.33.1` count. The API, MCP and the page lead still say "6 of 6 kernels accepted" (`kernels: 6`, `kernels_accepted: 6`). JSON lists Lean paranoid, nanoda, con-leche and con-ron as `accepted`, with no advisory marker. Only the HTML strip marks them "advisory".

Agents cannot see that the counted set is two. docs/verification.md says this is weaker, and that "the attestation says so". This also contradicts integration.md, which says kernel strips "mark advisory kernels".

**Evidence.** `GET /api/v1/theorems/corpus/QED.Statement.main` (environment `v4.33.1-core`): `"kernels": 6, "kernels_accepted": 6`, `kernel_verdicts` [Lean paranoid ok/accepted 4.36.0, nanoda ok/accepted, con-leche ok/accepted, con-ron ok/accepted …], no `counts`. MCP `get_theorem` returns the same. The page says "6 of 6 kernels accepted".

**Smallest fix.**
- Serialize `counts` (or `advisory`) in `kernel_verdicts`.
- Compute `kernels` and `kernels_accepted` over counted kernels only, or add `counted` and `counted_accepted`.
- Word the lead as "2 of 2 counted kernels accepted; 4 advisory".

### COR-08 Medium: pair theorems show no statement, the wrong module, and one run

**Where:**
- `crates/qed-verify/src/pipeline.rs:1585`: `type_text: String::new()` for the pair's declaration;
- `crates/qed-core/src/read/theorems.rs:442,445`: runs are matched by `d.name = $2`, the theorem's name, while a pair's declaration carries the candidate's name.

**What is wrong.**
- **No statement.** Every pair theorem renders its Lean statement as `theorem QED.Statement.main :` with nothing after the colon. This shows on the page, in the API `statement`, in MCP and in `statements.type_text`.
- **Wrong module.** Its module and file are the solution's (`QedSubmission`), not the challenge's.
- **One run.** Its run history shows only the latest run. The v4.36.0 pass (log 3) and the v4.36.0 fail (log 5) of the same theorem are missing.

AGENTS.md: "QED shows exactly what Lean checked."

**Evidence.**
- API: `"statement": "theorem QED.Statement.main : "`, `"module": "QedSubmission"`, `runs` = 1 entry (v4.33.1).
- The page shows "Verification runs 1 recorded", and the log holds entries 3, 4 and 5 for it.

**Smallest fix.**
- Describe the challenge's target (`qed-export --describe` on the sealed challenge), store its type text, and use `target_module`.
- Match a theorem's runs by `v.candidate_id` and project, or by `statement_sha256`, instead of the declaration name.

### COR-09 Medium: the OpenAPI document has drifted from the responses

**Where:**
- `crates/qed-web/src/openapi.rs:1-2`: "written by hand. A test checks that every route … appears here";
- `crates/qed-web/tests/site.rs:432-463`;
- AGENTS.md:112.

**What is wrong.** AGENTS.md says the OpenAPI document "is generated from the code and a test fails when they disagree". It is hand-written, and the test compares only the set of paths. The schemas have drifted:
- **The `Theorem` schema** declares `kernels` as an array of `Kernel`, but the response has an integer, with the array in `kernel_verdicts`.
- **Missing from the schema:** `doi`, `doi_url`, `model_reviews` (the trust fields that "sit beside `status`"), `first_verified_at`, `last_verified_at`, `kernels_accepted`, `listed` details and `pair_files`.
- **Declared but never sent:** `type` and `verified_at`.
- **`Verification`** lacks `declarations` and `verifier`.
- **`LogHead`** lacks `created_at`.

**Evidence.** I compared each schema's `properties` with a real response, using Python over `GET /api/openapi.json`, `GET /api/v1/theorems/…/Demo.uses_axiom`, `/api/v1/verifications/{id}` and `/api/v1/log/head`:

```
Theorem in response, not in schema: ['api_url','credit','docstring_is_authors','doi','doi_url','first_verified_at','kernel_verdicts','kernels_accepted','kind','last_verified_at','model_reviews','pair_files','slug','title']
Theorem in schema, not in response: ['type','verified_at']
Verification in response, not in schema: ['declarations','verifier']
LogHead in response, not in schema: ['created_at']
```

**Smallest fix.** Either way, fix the schema now:
- derive the schemas from the response types (`schemars` is already a dependency); or
- add a test that validates each route's real response against its schema.

### COR-10 Medium: re-verification never runs

**Where:**
- `crates/qed-worker/src/sweep.rs:43-80`;
- `crates/qed-worker/src/app.rs:106-146`, which only consumes `sweep` jobs;
- `docs/verification.md` "Re-verification";
- `docs/architecture.md:56`;
- AGENTS.md principle 3.

**What is wrong.** No code, CLI command or cloud manifest creates a `sweep` job. `grep -rn sweep crates scripts` finds only the consumer and `enqueue_verify`, and cloud `qed-held` has no CronJob. The same holds for ingest: architecture.md says "ingest adapters on schedules … sweeps on new Lean releases", and neither exists.

Even when a sweep job is inserted by hand, it does not do what the docs say:
- **Which candidates.** The environment query takes candidates with *any* QED verification in another environment (`v.environment_id <> $1`), not "whose latest run used an environment that is no longer current". The sweep doc comment says "of the same toolchain family", and the query has no such filter.
- **Which environment.** `choose()` prefers `payload.environment`, so pinned candidates re-run in their old environment.

**Evidence.** The code lines above. `qed-worker --help` lists no sweep command, and `git grep -n "CronJob\|sweep" origin/qed-held -- deploy/apps/qed` in cloud returns only README prose.

**Smallest fix.**
- Schedule sweeps, as a worker loop or a CronJob that inserts `{"reason":"environment"…}` and `{"reason":"sample"…}`.
- Restrict the query to each candidate's latest QED verification, filtered by toolchain.
- Make the re-run use the target environment.
- Or change the three docs to say re-verification is manual.

### COR-11 Medium: the untrusted `--describe` output chooses what a project lists

**Where:**
- `crates/qed-verify/src/analysis.rs:371-405` (`list`);
- `crates/qed-verify/src/pipeline.rs` "4. Analysis" (`described` is read from `exports/describe.jsonl`);
- `docs/verification.md:58,210`;
- the header of `deploy/lean/qed-export/QedExport.lean.in`.

**What is wrong.** The docs call `--describe` output "display only" and "shown but never hashed or trusted". The exporter's own header says the pretty printer "can run code the modules registered, so … its output is display text only".

Yet `analysis::list` iterates over the describe lines. Their `name` decides *which* export constants become the project's listed declarations. Their `instance` decides the kind, and their `module` and `line` decide attribution. The hashes and axioms do come from the export.

A describe process that untrusted code controls could do two things:
- omit declarations;
- list any constant of the export's closure under the project, for example a library theorem its statement uses. "Already proved?" would then name that project.

In verification terms this is not a false pass, but it is false provenance, decided on the untrusted side of the boundary.

**Evidence.** The code above. I tried to make it happen with a project that registers a `@[delab app.Evil.marker]` delaborator that prints a forged line. qed-export 4.36 did not run the delaborator: the type printed as `Evil.marker`. So I have no working exploit; the gap is between the documented boundary and the code.

**Smallest fix.**
- Have the trusted side keep only names it can attribute itself. For example: drop names present in the reference or in the environment's and dependencies' exports, and keep kind from the export only.
- And state in docs/verification.md that describe output selects the listed declarations.

### COR-12 Medium: the listing paths of `record()` and `counted_kernels` have no test

**Where:**
- `crates/qed-core/src/listing.rs:45-48` (`counted_kernels`);
- `crates/qed-core/src/db/record.rs:249-305`.

**What is wrong.** The listing tests build `CountedKernel` values by hand. `counted_kernels`, which reads `counts`, `family`, `own` and `standard_axioms_only` from an attestation, has no test.

The only test of `record()` passes `project_id = None`, so the theorem upsert, the pass-only gate and pair handling are never exercised. Nothing else in the workspace calls `record()` in a test; `grep -rn "record::record"` finds only `verify.rs:218`.

**Evidence.** Three mutations, each with `cargo test --locked -p qed-core --lib` against Postgres 16:

| Mutation | Result |
| --- | --- |
| M1 `listing.rs`: `let enough = own && other_family` → `own \|\| other_family` | caught: `two_independent_kernels_with_the_toolchains_own_are_needed` fails |
| M2 `listing.rs:47`: drop `s.counts &&`, so advisory kernels count toward the listing and appear in `declarations.kernels` | **survives**: 71 pass |
| M3 `record.rs`: judge every run, and upsert theorems for runs that did not pass | **survives**: 71 pass. Under M3 a run where con-leche rejected would list declarations that the other kernels accepted |

**Smallest fix.**
- A `counted_kernels` test over a v4.33.1-shaped attestation with advisory steps.
- `record()` tests with a project: a pass lists; a fail lists nothing (and, after COR-01, marks it failed); a pair upserts the target with the solution's statement hash.

### COR-13 Medium: a DOI keeps redirecting to its theorem after the statement changed

This is latent while `QED_DOI_ENABLED` is false.

**Where:**
- `crates/qed-web/src/pages/doi.rs:15-41`: `target()` redirects by `entry.id` and ignores `entry.subject`;
- `crates/qed-core/src/read/trust.rs:11-23`: the page shows a DOI only when `subject` equals the current statement hash.

**What is wrong.** ADR 0002 says "a changed statement is a new entry with a new DOI" and "a record with a DOI keeps a page". DOI rows are keyed by (theorem id, statement SHA-256), and a theorem row survives a statement change at a new commit. So the old DOI:
- disappears from the page;
- still redirects, with a 302, to the theorem page, which now shows a different statement.

The DOI resolves for good to a record of something else.

**Evidence.** I inserted a registered row for `Demo.add_comm'`. `GET /doi/10.99999/QED.2612.ABCDE` returns 302 to `/t/local-demo-88b4ab498ce4/Demo.add_comm%27`, and the page and API carry it, as designed. The resolver's query has no `subject` condition (doi.rs:25-31).

**Smallest fix.** In `target()`, redirect to the theorem only while `theorems.statement_sha256 = row.entry.subject`. Otherwise, redirect to that statement's verification, `/v/{id}` of the run that listed it, with a notice.

### COR-14 Low: docs/verification.md misstates the trust boundary

- **Logs are parsed.** `docs/verification.md:21` says logs are "never parsed for a verdict", but three steps read their own logs:
  - `classify_comparator` reads the comparator's last `error:` line to choose Fault or Rejected (`pipeline.rs:530-561`);
  - `build:project` turns a failure into a Fault on "read-only file system" (`pipeline.rs:1946`);
  - `fetch:source` takes the commit from its log (`pipeline.rs:1786`).

  None can produce a pass. The doc should say what each reads.
- **No message check.** `docs/verification.md:286` says that for nanoda and lean4lean "any exit other than 0 is a fault unless the kernel's own message says it rejected a declaration". No such check exists: `classify_kernel` makes 101 and 134 a Fault (`pipeline.rs:500-527`, test `kernel_exit_codes`).
- **Variable name.** `docs/verification.md:467` says `PISA_URL`; the code reads `QED_PISA_URL`.

### COR-15 Low: the listing's `family` fails open, and the profiles live outside the repo

**Where:**
- `crates/qed-verify/src/env.rs` `KernelSpec.family` ("Defaults to the kernel's name"), `own` defaults to false;
- `pipeline.rs:845` and `listing.rs:55`: `unwrap_or(&name)`;
- `Environment::load` validates neither.

**What is wrong.** A counted kernel whose environment file omits `family` becomes a family of its own. An env file that marks `lean-paranoid` `own: false` without a family would make Lean's checker plus its paranoid mode "two independent kernels", and the theorem would be verified.

The profiles that decide which kernels count (`env-*.json`) are not in the repository. They are in `/home/claude/qed-tools/envs` here, so no test or review covers them.

**Smallest fix.**
- Refuse to load an environment where a counted kernel has no `family`, or where no counted kernel is `own`.
- Check the production environment files into the repo with a test.

### COR-16 Low: SHA-256 commits are accepted and always fault

**Where:** `crates/qed-web/src/submit.rs` `normalise_commit` accepts 40 or 64 hex digits, but `pipeline.rs:1786` takes the checked-out commit from the line that is 40 characters long.

**What is wrong.** A 64-digit commit gives `head = ""`, then the Fault "checked out , not <commit>", retried five times.

**Smallest fix.** Accept lines of 40 or 64 hex digits, or refuse 64-digit commits at submission.

### COR-17 Low: small doc and spec drifts

- **`/api/v1/version` is missing from the OpenAPI document.** It is routed outside the API router (`lib.rs:142`), so the path test does not see it.
- **AGENTS.md:95 says "sqlx with compile-time checked queries".** No `query!` macro is used anywhere, and `crates/qed-core/src/db/mod.rs:4-5` says the queries are not compile-time checked. AGENTS.md says a departure needs an ADR, and there is none.
- **docs/architecture.md:30 and :36 say "every kernel re-checks every declaration … A declaration passes only if all of them accept" and "`lake comparator` with the six kernels".** Both are false for the v4.33.1 profile, where two module-replay kernels count and the comparator is advisory. The first is also false for conditional theorems, which two kernels decline.

## Docs: false claims, by file

- **AGENTS.md**
  - :112 "OpenAPI … generated from the code and a test fails when they disagree" (COR-09).
  - :95 compile-time checked queries (COR-17).
  - Principle 3, "re-verification … automatic" (COR-10).
- **docs/verification.md**
  - :21 "never parsed for a verdict" and :286 kernel message (COR-14).
  - :58 and :210, describe is "display only" and "never trusted" (COR-11).
  - :373-377, re-verification sweep, and "the theorem page shows the latest" (COR-10, COR-01).
  - :467 `PISA_URL` (COR-14).
  - "The worker records every run" holds, but a run can be left `running` (COR-06).
- **docs/architecture.md**
  - :18 "listed when its latest verification passed" (COR-01).
  - :30 and :36 every kernel, and the comparator with six kernels (COR-17).
  - :56 "ingest adapters on schedules … sweeps on new Lean releases" (COR-10).
- **docs/deployment.md:50** "the previous release runs against the newer schema" (COR-04).
- **docs/integration.md**
  - "A submitted repository now gets the worker's formats" (COR-02).
  - "Kernel strips … mark advisory kernels": only in HTML, not in the API or MCP (COR-07).
  - Its note that the v4.36.0 pair through the worker "has not been repeated" is now stale: I repeated it and it passes (below).

## What holds

- **Listing policy (end to end, v4.36.0 demo project).**
  - Five theorems are `verified`, and all six kernels show `accepted` in `declarations.kernels`.
  - `Demo.uses_axiom` is `conditional`, with axioms `[Demo.big, Quot.sound, propext]`, nonstandard `[Demo.big]`, con-leche and con-ron `declined`, and 4 of 6 accepted.
  - `Demo.todo` is `incomplete`. Its page is "not listed" with `noindex`, the API answers `400` for `status=incomplete` and `status=unchecked`, and its `first_verified_at` is null.
  - `first_verified_at` is set only for verified and conditional rows.
  - The v4.33.1 pair: counted `lean-4.33.1` (own, lean) and `lean4lean-4.33.1` (lean4lean); five v4.36 kernels and the comparator are advisory (`counts: false`).
  - v4.36.0: six counted kernels, and the comparator counted and `ok`.
- **The comparator fix.** The v4.36.0 good pair passes through `qed-worker drain`, comparator included. The attestation's step list matches the doc's profiles.
- **Statement hashes.** `statement_sha256` is equal across v4.33.1 and v4.36.0 for `∀ n, n + 0 = n`, and between the public project and its renamed private copy. The `statements` table has one row per hash and no public reader.
- **Trust boundary path.**
  - Steps go through `exec` → `classify(exit code, signal)` → `StepRecord`.
  - `analyze` reads the exports through bounded `read_export`.
  - `RunResult::of_steps`, then `seal()`, then `record()`, which re-checks the seal.
  - `judge` reads family and own from the operator's environment, not from untrusted output.
  - No code path updates `verifications`, `declarations` or `log_entries` outside tests, except `qed-web/src/seed.rs` (fixtures, refused in production). No migration touches them.
  - `verify-log` reports "4 entries; every link and every stored attestation checks", and the head signature is valid.
- **Migrations.**
  - `qed-worker migrate` applies all 11 on a fresh database: 1, 2, 3, 4, 101–105, 201, 202. A second run is a no-op.
  - `psql -f` one by one in order: each `ok`.
  - 0001's sqlx checksum equals SHA-384 of `origin/main:migrations/0001_registry.sql` (`66c0f331…`), and `git diff origin/main -- migrations/0001_registry.sql` is empty.
  - Changes are additive: new tables and columns, check constraints widened by drop and add, and derived materialized views recreated. 0004 only backfills `projects.repo_key`.
  - The 0105 views filter `visibility = 'public'` on theorems and projects, and the candidate and verification counts too.
- **Visibility.** The private copy is in no list, sitemap, feed, export, project list or log label. Its theorem and project answer 404.
- **API.**
  - Unknown parameters get 400 with `did_you_mean`.
  - Errors use the envelope `{error:{code,message,next}}`.
  - Paging through `/api/v1/theorems` with `limit=1` under each sort gives the same 7 items as `limit=100`, with no duplicates.
  - `/api/v1` has no batch or field selection; `fields=` gets a 400, as documented.
- **Trust features.**
  - The worker logs `"trust services","dois":false,"reviews":false`.
  - `doi`, `doi_url` and `model_reviews` sit beside `status` in the API and MCP.
  - `GET /doi/{doi}` answers 302 to the page, case-folded, and an unknown DOI gives a 404 envelope.
  - The DOI is in JSON-LD `identifier` and `DC.identifier`, with no `citation_*` tags.
- **Timeouts.**
  - Rekor 30 s, and submission at most 60 s.
  - DataCite 30 s with 5 s connect; the review providers 300 s with 10 s connect.
  - `git ls-remote`; the step limits, local and kube; the pool's acquire timeout and statement timeout.
  - object_store and kube-rs use their default timeouts.

## Commands run

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse HEAD origin/integration` | both `60bb558` |
| `cargo build --locked -p qed-web -p qed-worker -p qed-verify` | ok (3m12s) |
| `cargo test --locked --no-run` for all six crates | failed: `No space left on device` (shared disk), not retried |
| `qed-worker migrate` twice; `psql -f` each migration in order on a second database | all applied; second run no-op; each `ok` |
| `sha384sum` of 0001 on main and here, compared with `_sqlx_migrations.checksum` | equal |
| `qed-worker submit-project` (demo, private copy); good pair on both toolchains by SQL; `qed-worker drain` | 4 runs `pass` (log 1–4), 3m46s |
| `qed-worker sign-head`; `qed-worker verify-log` | head 4 signed; chain, attestations and signature check |
| qed-web; curl and MCP on the routes named in the findings | as quoted |
| re-run with a rejecting lean4lean (COR-01) | 2 runs `fail` (log 5, 6); theorems stay verified |
| resubmit with another environment (COR-05) | "enqueued 1", no job, candidate `queued` |
| forced attestation write error, `max_attempts = 1` (COR-06) | run and candidate `running`, job `failed` |
| `POST /api/v1/submissions` + drain (COR-02) | `skipped`, "toolchain None" |
| `_sqlx_migrations` row 203, then `qed-worker migrate` (COR-04) | `migration 203 was previously applied but is missing` |
| `cargo test --locked -p qed-core --lib` (Postgres 16, `qed_test`) | 71 passed |
| the three mutations (COR-12) | M1 caught; M2 and M3 survive (71 pass each); sources restored |
| `cargo test --locked -p qed-verify --no-run`, then its unit tests | 26 passed (lib), 0 (bin) |
| attack corpus, `QED_TEST_ENV=env-test-v4.36.0-core.json`, `--test-threads=1` | 51 passed in 311 s |

### Not run, and why

- **Test suites of qed-worker, qed-web, qed-doi and qed-review.**
  - Why: the shared disk reached 100% during my first test build (`rustc-LLVM ERROR: … No space left on device`), and the lead asked for no further builds from new paths.
  - Consequence: the OpenAPI path test (`tests/site.rs`) did not run. I compared the schemas with real responses instead.
- **The attack corpus on v4.33.1.** Not run: one toolchain only, by the lead's instruction.
- **`cargo deny`, clippy and fmt.** Not run, to stay off the disk.
- **No Kubernetes executor test.** I used the local executor only.

Clean-up: qed-web stopped; Postgres stopped and `/tmp/cor/pg` deleted; `/tmp/cor`, `/var/tmp/cor-work` and the worktree removed (`git worktree remove --force /tmp/cor/src`).

not clean
