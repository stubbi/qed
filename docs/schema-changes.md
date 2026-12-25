# Schema changes

Newest first. Every migration is additive; `0001_registry.sql` is never edited. Engine migrations
are `00NN_*.sql`, site migrations `01NN_web_*.sql`.

## 0476_pair_diagnostics.sql (engine, 21 Dec 2026)

One new table for optional replay after a single FC statement pass. One row
per selected verification. A separate UUID names its disposable workspace.
The partial index covers reservations with an expiry, including expired
ones left after a crash. Both schedulers and the reaper check absolute expiry.
A nullable report digest names the unsigned blob. Missing reports have no
bearing on the log or verdict. Access follows 0401. No backfill. Leave the
flag off until old schedulers have drained.

## 0470_library_indexes.sql to 0474_library_index_uses.sql (engine, 20 Dec 2026)

The library index of ADR 0057, Work 2 (docs/library-index.md). Six new tables:
`library_indexes`, `library_index_parts`, `library_index_modules`, `library_index_decls`,
`library_index_syntax` and `library_index_uses`. Nothing else changes, and nothing is backfilled.

- Lock behaviour: the tables are new and empty and reference only each other, so the migrations
  take no lock on an existing table.
- Writer: the worker, which inserts, updates and deletes (the default grants of
  `0401_access_roles.sql`). The site reads. The signer has no access. No row is written until the
  worker that builds the index ships, behind a setting that is off by default, and nothing reads
  the index until ADR 0057's Work 4. The previous binary reads none of these tables.
- Every table is keyed by the image digest. Rows of a superseded index are deleted in batches of
  declarations, then the index row, whose deletion cascades to the rest.
- Size, measured on `v4.33.1-fc-9097e2f9`: see docs/library-index.md, "Measured".
## 0459_batch_jobs_in_flight.sql (engine, 20 Dec 2026)

New partial index `jobs_verification_batch_in_flight` on `jobs (id)`, for jobs that are queued or
running with `payload->>'via' = 'verification-batch'`: the batch jobs in flight, at most the
in-flight limits of the granted accounts together. Before it accepts a batch, `submit` counts the
account's batch items in flight from it (`verification_batches::ACTIVE`), looking up each job's
item and batch by key. The statement it replaces joined every item the account had ever sent, so
its read grew with the account's history. No column, row or verdict changes. A plain build in the
migration's transaction, as in 0419 and 0448: it holds SHARE on `jobs` while it reads the table
once, so job writes wait and reads go on. The migration sets `lock_timeout` to 5 s.

## 0458_check_upload_limits.sql (engine, 20 Dec 2026)

Limits of check uploads (ADR 0056, Work 7; #357, review round 2). Two new tables and one new
column. Nothing is backfilled, and nothing is written while `QED_EXPORT_CHECKS` names no
environment.

- `check_sources`: each source of an account's checks once, by SHA-256, with its bytes. A new
  source counts against the account's upload bytes of the last day; a resend counts nothing. The
  site inserts, and its hourly sweep deletes rows older than 7 days; the bytes stay in the blob
  store, since a sealed check's record names its source.
- `check_upload_charges`: an upload that recorded no export, charged against the day's bytes: one
  the site stopped reading (too slow, past its deadline, broken off) at its declared length or 16
  MiB, one it read and refused at the bytes read (`upload_refused`). The site inserts; the sweep
  deletes rows older than 7 days.
- `limit_plans.export_uploads_at_once` (not null, default 1) and `account_limits.export_uploads_at_once`
  (null takes the plan's), both 1 to 64: how many exports an account uploads at once to one site
  process. Adding a column with a constant default rewrites nothing. The migration sets a
  `lock_timeout` of 5 s, so it fails rather than queue reads of limits; run it again then.

No verdict, run, candidate or attestation changes. The previous binary reads none of these.

## 0457_account_limits.sql (engine, 19 Dec 2026)

Limits per account, which the owner raises by hand (docs/operations.md, "Limits per account").
New table `limit_plans (name, api_requests_per_minute, mcp_requests_per_minute, drafts_per_hour,
batch_items_per_hour, batch_bytes_per_hour, batch_items_in_flight, check_requests_per_minute,
export_checks_in_flight, kernel_seconds_past_30s_per_month, upload_bytes_per_day, updated_at)`,
every limit `bigint not null` with a check from 0 to its largest value, and one row `default`:
600, 300, 20, 100, 104857600, 10, 600, 4, 0, 1073741824. New table `account_limits (account_id`
primary key referencing `identities`, `plan` default `'default'` referencing `limit_plans`, one
nullable override per limit with the same checks, `note`, `updated_at)`: a null override is the
plan's value, and an account without a row is on `default`. New table `account_limit_changes (id,
account_id, plan, changed_by, old_values, new_values, note, changed_at)` with the index
`account_limit_changes_account`: every change to a plan or an account, exactly one of `account_id`
and `plan` set. Writers: `qed-worker limits` and `issue-verification-token`, as the worker; the
site reads them (`qed_core::db::account_limits::effective`, 30 s in each process) and writes none.

Each row of `verification_clients` gave its `items_per_hour`, `bytes_per_hour` and `in_flight` to
a new `account_limits` row as overrides, with a change by `migration 0457`, so no client's limit
changed. Those three columns are read by nothing since; every change to an account's or a plan's
limits copies the batch limits in force into them, for replicas on older code during a rollout.
Their checks now allow 0 to 100,000,000 items an hour, 0 to 1,000,000 in flight and 0 to 1 TiB an
hour, the bounds of `account_limits`, where 0315 capped items at 10,000. `enabled`, `environments`
and the credentials are unchanged: a grant is access, and a limit is a separate step.

New index `account_limits_native_drafts` on `candidates (owner_id, created_at)`, partial on
`source_id = 'native'`: a draft push counts the account's new drafts of the last hour from it, so
the limit holds across site replicas. A plain build in the migration's transaction, as in 0419 and
0448, and the migration's first statement: every write to `candidates` (new drafts, batch items,
workers recording states) waits for the build and reads do not. No other lock is taken before
it, and the rest of the migration commits within milliseconds of it. The migration sets `lock_timeout` to 5 s. No verdict or attestation changes.

## 0456_check_intake.sql (engine, 19 Dec 2026)

The migration sets `lock_timeout` to 2 s for its foreign keys and indexes.

Intake of checks of submitted exports (ADR 0056, Work 7; docs/verification.md, "Exports a client
compiled"). Three new tables and two indexes. Nothing is backfilled, and nothing is written while
`QED_EXPORT_CHECKS` names no environment.

- `check_exports`: one row per export an account uploaded, as the intake scan found it (the bytes
  are in the blob store). The site inserts, and its hourly sweep deletes rows no check used for 7
  days; the bytes stay in the store. Index `check_exports_owner_uploaded` sums an account's bytes
  of the last day.
- `verification_batch_checks`: the check items of a verification batch with the check made for
  each, or the refusal that made none. The site inserts, and updates `claimed_at` (a process's
  claim, two minutes) and the settlement.
- `check_requests`: the check an `Idempotency-Key` made. The site inserts, updates and deletes; the
  sweep removes rows older than 7 days.
- Index `export_checks_owner_created` on `export_checks (owner_id, created_at desc, id desc)`, for
  an account's list and its batch checks in flight. `export_checks` is new and empty in 0453, so it
  builds at once.

No verdict, run, candidate or attestation changes. The previous binary reads none of these tables.

## 0453_export_checks.sql (engine, 19 Dec 2026)

Checks of submitted exports (ADR 0056, Work 6; docs/verification.md, "Checks of submitted
exports"). Nothing writes a row here while `QED_EXPORT_CHECKS` names no environment, the default.
The migration sets `lock_timeout` to 2 s. It rolls back if it cannot get a lock on the queue,
runs or verifications in time. Retry after the competing transaction finishes.

- New table `export_checks`: one row per request of the kind `export` that the intake accepted,
  with the request as given (`export_check::Request`), its state (`queued`, `started`, `ended`),
  its path (`lane` or `batch`), the deadline of a queued check, its job and run, its attempts, the
  reservation it holds and what it was charged, when its counted kernels were done, and how it
  ended (`outcome`, `code`, `reason`, `next_step`, `detail`, `verification_id`). Every request is
  stored private until ADR 0056's Work 9. Partial indexes serve the cap
  (`export_checks_in_flight`: started lane checks), the rank of batch items
  (`export_checks_batch_started`), the queue (`export_checks_queued`, `export_checks_deadline`),
  the started checks by job for the waits and the metrics (`export_checks_started`) and the
  advisory backlog (`export_checks_counted`); each count reads its index, which a test checks with
  the plan. Writers: the site inserts (`export_checks::create`); the worker updates. An account's
  cap and budget are `export_checks_in_flight` and `kernel_seconds_past_30s_per_month` of
  `account_limits` and `limit_plans` (0457).
- New table `export_check_budgets`: per account and UTC month, the seconds reserved by attempts that
  run and the seconds charged. Writer: worker.
- New triggers `export_checks_notify` (channel `qed_export_check`, payload the check's id, on a
  change of state, path or counted time) and `jobs_notify_export_check` (channel
  `qed_export_check_job`, payload the job's id, when a check job is queued).
- `runs.kind` and `verifications.kind` also allow `export`; the checks are added `not valid`, so
  no table is scanned.

No existing verdict, run, candidate or attestation changes. The previous binary reads none of
the new tables and never claims a check job.

## 0450_registry_entries.sql (engine, 19 Dec 2026)

Registry entries and registry modules of ADR 0056, decision 6 (docs/verification.md, "Registry
entries"). Twelve new tables: `registry_namespaces`, `registry_modules`, `registry_module_closure`,
`registry_entries`, `registry_module_entries`, `registry_constants`, `registry_library_refs`,
`registry_bindings`, `registry_checks`, `registry_check_kernels`, `registry_trusted_checks` and
`registry_run_imports`. Nothing else changes, and nothing is backfilled.

- Lock behaviour: the tables are new and empty, so their indexes build at once. The foreign keys
  take a SHARE ROW EXCLUSIVE lock on `environments`, `identities` and `verifications` until the
  migration commits, which is milliseconds. `set local lock_timeout = '2s'` makes the migration
  fail and be retried rather than queue writes to those tables behind a long transaction.
- Writer: the worker, which appends and never updates or deletes (both are revoked from
  `qed_worker_access`). The site reads. The signer has no access.
- No row is written while `QED_EXPORT_CHECKS` names no environment, and it names none until ADR
  0056's qualification gate passes. The previous binary reads none of these tables.
- A module and an entry are once per scope: `(module_sha256, scope_owner)` and
  `(entry_sha256, scope_owner)` are unique, with `nulls not distinct` for the public scope. A
  lookup probes each scope on its own key, so another owner's private row is never read.
- An entry may be in many modules of its scope: `registry_module_entries` lists each module's
  entries in order, and a run that repeats an entry its scope holds lists the stored row again.
- A namespace binds each name, and each display name (a name without its private prefix), once
  whatever the scope: `registry_bindings_key` and `registry_bindings_display` on
  `(namespace_id, kind, name)` and `(display_name, namespace_id, kind)`, which leads with the
  display name so that a lookup by name reads only the first.
- A run is the check of one module: `registry_checks.verification_id` is unique, and a run's
  module is found through its `made` check, so a later run of a module the scope holds is recorded
  against it. The module, the environment, the image and the kernels' results are read from the
  run's sealed attestation, which must be the one `log_entries` holds for the run.
- `registry_trusted_checks` is keyed by module, verifier, environment and library image.
- `registry_run_imports` holds the registry modules each run of the export kind imported, so a
  defect record finds a run that made no module.
- Whether a module counts is computed when asked, from `registry_checks`, its kernels' verdicts,
  `registry_trusted_checks` and the active defect records. Nothing is updated when a record
  arrives or is withdrawn.

## 0448_web_project_pages.sql (site, 19 Dec 2026)

New index `web_projects_repository` on `projects (split_part(repo_key, '//', 1))`, partial on
`repo_key is not null`: a project page finds the other Lake projects of its repository with it.

New table `web_project_runs (verification_id, project_id, finished_at)` with the index
`web_project_runs_recent (project_id, finished_at desc, verification_id desc)`: each QED run under
the project of its build, else of its candidate, so that a page of a project's runs reads one page
of the index. Writer: the trigger `web_project_runs_add`, after each insert into `verifications`,
with its `search_path` pinned to the schema.
The backfill is one insert from `verifications`, `builds` and `candidates`. No verdict or
attestation changes.

## 0447_project_addresses.sql (engine, 18 Dec 2026)

New column `projects.address` (text, not null, unique index `projects_address`): the path a
project's pages live under. `owner/repo` for a GitHub repository, `owner/repo/dir` for a Lake
project in one of its directories, `src/host/path` for other hosts, `handle/project` for a project
of a QED account, `{o}/{r}` from `repo_url` for a registered project with a GitHub repository and
no key, and `p/slug` for the rest, and for any address with a segment `-`. The function `project_address(repo_key, slug, owner_id,
repo_url)` computes it, and the trigger `projects_address` sets it on every insert and on every
update of those four columns; an address another project holds falls back to `p/slug`. Writer:
the trigger, so every writer of `projects` gives the same address. The backfill is one statement with
the trigger off. Of the projects that name one address, repositories come first, so that a GitHub
owner keeps its address against a QED project of the same name (ADR 0013); then registered
projects, then account projects, each oldest first. The others get `p/slug`. The index is built
right after it. No verdict or attestation changes.

## 0446_toolchain_stats.sql (site, 19 Dec 2026)

New materialized view `web_toolchain_stats`: per Lean toolchain, the public verified and
conditional theorems (`listed`) and the newest finished QED run (`last_run`). A verification
belongs to the environment it names, else its build's. It reads no attestation. The site refreshes
it with the other summaries (`read::stats::VIEWS`); `/toolchains`, `GET /api/v1/toolchains` and
`list_toolchains` read it. No verdict changes.

## 0445_toolchain_demand.sql (site, 19 Dec 2026)

New table `toolchain_demand`: one row per toolchain string, account and entry point (`native`,
`batch`, `learn`) for a request QED refused because no environment serves the toolchain (ADR 0052).
Asking again moves `at`. Writer: site. Reader: `read::toolchains`. No verdict, run or candidate
changes; nothing reads it into a verdict.

## 0442_input_cache.sql (engine, 19 Dec 2026)

A cache for identical inputs (ADR 0055 decision 7, ADR 0025 decision 3; docs/verification.md,
"Identical inputs"). Additive: three new tables, no verdict or attestation changes.

- `input_cache_workers`: one row per live worker, its binary's SHA-256 and, per route
  (`source:<toolchain>`, `course:<toolchain>`, `pair:<environment>`), the prefix of the key it would
  verify under. Writer: the worker, before it takes its first job and then every 15 seconds,
  removed when it stops. Reader: site.
- `input_cache`: verdicts that may answer a later identical input, one row per verification, found
  only by a digest of a scope and the key (`owner_sha256`, `public_sha256`). Writer: the worker, in
  the transaction that records a pass or fail; it removes a candidate's rows when it records a
  later pass or fail of it, and queues a run of every draft a removed row answered. The site
  updates `public_sha256` only (column grant), when it publishes the verification's draft. Reader:
  site.
- `input_cache_hits`: a draft answered from the cache, pointing at the verification that answered
  it, with its attestation digest and date. Writer: the site (insert only), in the transaction that
  makes the draft; a later run of the draft leaves the row as history. Reader: site and worker.

## 0441_interactive_lane.sql (engine, 19 Dec 2026)

- New partial index `jobs_interactive_ready` on `jobs (priority, cost_class, run_after)` for queued
  interactive verify jobs (priority below 0): while room is held for checks and the rest of the
  room is full, a claim takes a check alone (`jobs::CLAIM_INTERACTIVE`) and reads them in claim
  order and no batch row. Built in the migration's transaction, as `jobs_verify_ended`, before the
  triggers. A test fails when that claim reads 100 or more blocks beside 100,000 queued batch jobs.
- New trigger `jobs_notify_interactive`: a write that makes an interactive verify job queued
  notifies `qed_interactive_job` with the job's id. The worker's one listener wakes its job loops.
- New triggers `candidates_notify_check`, `jobs_notify_check` and `run_steps_notify_check`: a change
  of state of a private candidate, of its interactive verify job, or of a step of its private run
  notifies `qed_check` with the candidate's id. The site's one listener wakes the event streams of
  `/learn/{course}/checks/{id}/events` and `/api/v1/native/drafts/{id}/events`. A payload holds an
  id and nothing of the candidate. No row changes. Writer: worker and site; listeners: worker and
  site.

## 0440_input_refusals.sql (engine, 19 Dec 2026)

A refusal is a fault that QED's own policy decided from a run's inputs alone (docs/verification.md,
"Refusals"). New table `input_refusals`: one row per candidate's inputs (`candidate_id`,
`input_generation`) and policy, with the verifier and the verification of the latest refusal. A
refusal under a new verifier replaces the row, so the table holds at most one row per inputs and
policy. The worker writes it in the transaction that records the run, and ends the job instead of
trying it again. The fault sweep leaves out a candidate whose current inputs have a row under the
input policy and its own verifier. On `registry_package_capture_retries`, the new state and outcome
`refused`: a capture the capture policy refused, final for its row, which is never scheduled again.
Writer: worker. No verdict, run, candidate or attestation changes. The previous binary reads
neither and runs refused candidates again, as before.

## 0439_web_statement_constants.sql (site, 19 Dec 2026)

New column `statement_shapes.constants` (text array) with the GIN index
`statement_shapes_constants`: the constants a statement's printed type names, by name or by the
notation it writes, kept when the declaration's `uses` has them (`qed_core::read::constants`).
The site computes it with the shapes; `shapes::VERSION` 5 queues every older row again, which the
site's shape loop works through at start. New materialized view `web_search_constants` (name,
lower-case last part, how many listed public theorems name it), refreshed with the slow views; the
worker only reads it and the site has MAINTAIN on it. Search and the statement lookup read both.
Writer: the site. Derived from `declarations`; no verdict, run or attestation changes.

## 0438_interactive_jobs.sql (engine, 19 Dec 2026)

- New partial index `jobs_verify_ended` on `jobs (finished_at) include (priority)` for verify jobs
  that ended (`done` or `failed`): the claim reads whether the last one was interactive
  (`jobs::BATCH_TURN`) in one backward step. Built first, in the migration's transaction, as
  `jobs_running_group`: writes to `jobs` wait for the build, and the migration holds that lock
  before the row locks of the update, so a draft sent meanwhile cannot deadlock with it. A test
  fails when the read scans the ended jobs.
- Queued verify jobs that a person waits for move to priority -100
  (`jobs::INTERACTIVE_PRIORITY`): the jobs `native::enqueue` queued (`payload.via` `native`) and
  course checks (`payload.course` true). Course checks were queued at 300 and drafts at 100.
  Running and ended jobs, and a sweep's or a retry's job of a draft, keep their priority. A job
  already below zero is left alone, so a second run changes nothing. Only queued verify jobs are
  read, about 7,900 in production. No verdict, run or candidate changes. Writer: worker and site.

## 0437_run_adoption.sql (engine, 19 Dec 2026)

A run whose worker stopped may be taken up by the next worker with the step Jobs it left (ADR
0053). `runs.state` may also be `suspended`: the run of a job put back by a stop or a lease that
ran out, kept for the job's next claim. New columns `runs.suspended_at` (timestamptz, when it was
suspended) and `runs.resumes` (integer, default 0, how often it was taken up). New column
`jobs.resume_run` (uuid): the suspended run a queued job takes up when it is claimed; such jobs are
claimed first. New columns `library_replays.adopt_until` (timestamptz: until when a root put back by
a stop keeps its run id) and `library_replays.resumes` (integer, default 0). New table
`run_step_journal` (`run_id`, `identity_sha256`, `entry` jsonb, `recorded_at`): each attempt of a
run's steps that ended and whose outputs were copied back and checked, by the SHA-256 of its step
Job's identity, with the digests of its log and its copy back's index in the staging bucket.
Housekeeping deletes the entries of runs that no longer run. The state check
(`runs_state_check`) and the checks that `resumes` is not negative are added `not valid`; the
three partial indexes (`runs_suspended`, `jobs_resume`, `library_replays_adoptable`) are plain
builds. Writer: worker. A journal entry stands for an attempt only when a fresh run would make the
same one; no verdict, record or attestation changes.

## 0436_runs_finished.sql (engine, 19 Dec 2026)

- New index `runs_finished` on `runs (finished_at) include (state, result, visibility)` where
  `finished_at` is set. `GET /api/v1/status` counts the runs of every visibility that ended in the
  last hour and day (only public runs by verdict), and reads when the last run ended with a result
  (`qed_core::read::registry::RUNS_SQL`).
  Without the index each call reads all of `runs`, which keeps every run. A test fails when the
  counts scan the table. Reader: site.

## 0435_library_replay_resilience.sql (engine, 19 Dec 2026)

The library replay keeps going on its own and says where it stands (ADR 0048, decisions 8 to 10).
New columns on `library_replays`: `created_at` (when the root's row was first written; rows that
exist get the migration's time) and `room_waits` (waits for room since the root's last record,
default 0). Both have constant defaults, so the table is not rewritten. New table
`library_replay_splits`: one row per root split into its halves after it ran out of memory or
time, referencing the root's row; evidence, so the worker appends and never changes or removes
one. New table `library_replay_plans`: the worker's plan for an image under one key, one row per
key, which it replaces on each pass of its loop; `GET /api/v1/status` reads it. Writer: the
worker. No verdict or attestation changes; a root's record is now `qed.library-replay/v3`, which
adds `memory_bytes`.

## 0434_job_interruptions.sql (engine, 19 Dec 2026)

New column `jobs.interruptions` (integer, default 0): how often a job's run was cut off because
its worker stopped, told to (`jobs::release_held`) or killed, when its lease ran out
(`jobs::release_expired`). The first 20 lease expiries of a job use no attempt
(`jobs::MAX_INTERRUPTIONS`); a stop the worker was told of never uses one. Its check
(`jobs_interruptions_check`, not negative) is added `not valid`, so the migration does not scan
`jobs` under its lock. The migration gives back the attempt of each queued job whose last run
ended when its lease ran out (`last_error` `the worker stopped renewing its lease`) and counts it as
one interruption; the causes of earlier runs are not recorded. Writer: worker. No verdict, run,
candidate or attestation changes.

## 0433_certificate_record.sql (site, 18 Dec 2026)

New nullable column `certificates.record` (jsonb): how the work happened, computed from the
learner's rows when the certificate is issued (`worked_from`, `worked_to`, `checks`,
`first_check`, `lean_tasks`) and the check that submitted the final project (`project`: `task`,
`check`, `title`). Null on every existing certificate; their page shows no record. Its check
(`certificates_record_check`, a JSON object or null) is added `not valid`, so the migration does
not scan the table. Writer: the site, as before. No verdict or attestation changes.

## 0432_learn_project_fingerprint.sql (site, 18 Dec 2026)

`learner_checks.outcome` may also be `same_project`: the course's final submission sent by
another learner earlier with the same project, and solved. New columns on `learner_solved`:
`project_sha256`, the fingerprint of the project a solved final submission judged
(docs/learn.md), and `project_submitted_at`, when its check was sent; both null for every other
task and for older rows. Its check (`learner_solved_project_sha256_check`, 64 lowercase hex
digits) and the widened outcome check are added `not valid`, so the migration does not scan
either table under its lock. New partial index `learner_solved_project` on `(course, task,
project_sha256)` for the lookup, built before `learner_checks` is locked. Writer: the site, as
before. No verdict or attestation changes.

## 0431_course_module_graphs.sql (engine, 18 Dec 2026)

New column `declarations.closure_sha256`: the Merkle hash of a constant and everything it refers
to, transitively. New table `module_graphs`: one row per verification of a course draft, with each
constant its own module adds, auxiliary and unlisted ones included, and the constants it refers to
directly. Both are written for course drafts only (docs/verification.md, Listing); null or absent
for other runs and older rows. Writer: the worker, in the transaction that records the run.
`module_graphs` is evidence: the worker appends and never changes a row. The column's check
(`declarations_closure_sha256_check`, 64 lowercase hex digits) is added `not valid`, so the
migration does not scan `declarations` under its lock; every existing row is null. No verdict or
attestation changes.

## 0430_learn_outcomes.sql (site, 18 Dec 2026)

`learner_checks.outcome` may also be `warnings`, `forbidden`, `other_error`, `not_minimal`,
`not_equivalent` and `plan_changed`, the outcomes of `qed_core::learn_rules::evaluate`. New
column `region_end`: the first line after the learner's region, so messages and declarations are
placed inside or outside it; null on older rows, whose region runs to the end of the file.
Both checks are added `not valid`, so the migration does not scan the table under its lock.
Writer: the site, as before. No verdict or attestation changes.

## 0429_learn_requirements.sql (site, 18 Dec 2026)

Course tasks of four kinds. `learner_checks.reference_id` may be null: a task with requirements is
judged on the learner's own file. New columns on `learner_checks`: `expect` (the declarations the
task asks for), `requirements` (the snapshot judged, default `{}`) and `region_sha256` (the part
of the file the learner wrote). Existing rows are proof checks with a reference and are unchanged.
New table `learner_answers` (`learner_id`, `course`, `task`, `task_sha256`, `answered_at`): a
question task answered right. New table `learner_findings` (`kind` registry or pull_request,
`subject`, `answers`, `state` pending, solved, wrong or waiting, `detail`, `verification_id`,
`created_at`, `settled_at`): what a learner sent for a registry or pull request task. Writer: the
site, which has insert and update on both. No verdict or attestation changes.
## 0428_signed_in_home.sql (site, 18 Dec 2026)

What the signed-in home at `/` reads (`crates/qed-web/src/pages/feed.rs`), each inside one project
or along one index, so that a request does not grow with the size of QED.

- `web_owner_stats`, a materialized view: per GitHub owner, `verified` (summed over its public
  projects from `web_project_stats`) and `field` (the top-level field of its largest project).
  Refreshed after `web_project_stats` with the summary views (`stats::VIEWS`); the site gets
  MAINTAIN on it, the worker only reads it. People to follow walk `web_owner_stats_verified`,
  largest first, until three are found that the account does not follow.
- `web_builds_project_recent` on `builds (project_id, created_at desc)` and
  `web_verifications_build_recent` on `verifications (build_id, finished_at desc)`: a project's
  newest builds and each build's newest runs, for Recent runs.
- `web_candidates_project_recent` on `candidates (project_id, updated_at desc)` where a project is
  set, and `web_candidates_project_waiting` on the same columns where the candidate is queued or
  running: runs recorded against a candidate, and projects waiting for a run.

## 0427_profile_summary.sql (site, 18 Dec 2026)

What a profile reads for its numbers and its most used results (`qed_core::read::owners`), per
project, so that a page never sums over an account's results.

- `web_project_usage`, a materialized view: per project, `uses` (the sum of `web_usage_stats.used_by`
  over its listed public results) and `most_used` with `most_used_by` (its six most used results and their uses). Refreshed after
  `web_usage_stats` with the slow summaries; the site gets MAINTAIN on it, the worker only reads it.
- `web_project_days`, a materialized view: per project and UTC day, `n`, the listed public results
  QED first verified that day. The activity grid sums a year of these rows per project.
- `web_project_checks`, a materialized view: per project, `checked_at`, when a public QED run of it
  last finished with a verdict, passed or failed. It is the date "last checked by QED".
- Both are refreshed with the summary views (`stats::VIEWS`); the site gets MAINTAIN on them, the
  worker only reads them.
- `web_projects_owner` on `projects (owner_id)` where it is set: the projects an account published
  itself.
- `web_follows_handle_page` on `follows (handle, created_at desc, follower_id desc)` where no
  account is followed: a page of the followers of an unclaimed owner, newest first, without
  sorting every follower. An account's followers are read through `web_follows_identity_recent`.

## 0426_feed_events.sql (site, 18 Dec 2026)

Indexes for the feed on Home and profiles (`qed_core::read::feed`); no table or column changes.
Each feed query reads newest first through one of them, or through `web_verifications_finished`
for Checked again, and stops after the page it needs.
`tests/site.rs` checks that each query uses them and that none scans a table.

- `web_projects_repo_owner` on `projects (split_part(repo_key, '/', 2))` where the key is a GitHub
  one: the projects of the owners an account follows or is, without reading every project.
- `web_theorems_listed_public_new` on `theorems (first_verified_at desc, project_id desc)` where
  the result is listed and public: New across QED steps from one (time, project) pair to the
  next, so a run that verified many results at once is one step.
- `web_theorems_project_listed_new` on `theorems (project_id, first_verified_at desc nulls last,
  id desc)` where the result is listed and public: a project's days, the count of one day (capped
  at 10,001 rows), and whether it had results before a run started, each read inside the project.
- `web_follows_identity_recent` on `follows (identity_id, created_at desc)`: who followed an
  account, newest first, a page at a time.

Sizes on the seeded development database (402 listed results): `web_theorems_project_listed_new`
40 kB, `web_projects_repo_owner` and `web_theorems_listed_public_new` 16 kB each,
`web_follows_identity_recent` 8 kB.

## 0425_profile_settings.sql (site, 18 Dec 2026)

- New column `identities.avatar_removed_at`: set when an account removes its picture, cleared when
  it uploads one. While it is set, signing in with GitHub does not fetch the GitHub picture again.
  Writer: site.
- The site may also update `follows.handle`, so that a handle change (offered only to an account
  whose handle was reserved after it chose it) keeps the account's followers.

## 0424_native_profiles.sql (site, 18 Dec 2026)

- New columns on `identities`: `biography` (at most 160 characters), `affiliation` (100),
  `location` (60), `website` (`https://` only, 200), `orcid` (checked format; the site also checks
  the check digit) and `pinned` (at most 6 theorem ids). Writer: site.
- New table `avatars`: one image per account (`identity_id`) or per GitHub account (`github_id`),
  a large and a small copy with size limits, and the SHA-256 of the source. Writer: site.
- New column `follows.identity_id` and index `follows_identity`: a follow points at the account
  or claimed owner it meant when it was made, so a handle that changes hands keeps its old
  followers away from the new holder. Backfilled from account handles, then from owner claims.
  The site may update only this column.

## 0423_library_replays_status.sql (engine, 14 Dec 2026)

- New index `library_replays_status` on `library_replays (image_sha256, kernels_sha256,
  started_at) include (state, updated_at)`. `GET /api/v1/status` reads each library image's
  replay from it alone: one backward probe per key finds the key and its newest start, and only
  the newest four keys of an image are counted. A scan of the table read 5,419 blocks in 32 ms at
  27,040 rows; with the index the read takes 403 blocks and 1.8 ms. A test fails when rows of keys
  the status does not show make it read more. Reader: site.

## 0422_library_replay_interruptions.sql (engine, 14 Dec 2026)

- New column `library_replays.interruptions` (integer, default 0): how often a root's run was cut
  off without a record for a reason outside it, a worker that stopped renewing its lease or no
  room for a step's retry with more memory. The first 40 use no attempt (ADR 0048, decision 4).
  Writer: worker.
- A root's record is `qed.library-replay/v2`: it adds `attempt` and `interruptions`.

## 0421_batch_publications_refused.sql (engine, 13 Dec 2026)

- New partial index `batch_publications_refused` on `batch_publications (source_id)` where
  `state = 'source_refused'`. Every `publish` job reads its source's items refused for what
  GitHub showed (`begin_check`), and a final refusal of a source reaches them; both read the
  whole table without it. A test fails when either reads more than 100 blocks.

## 0416_batch_publications.sql (engine, 13 Dec 2026)

Publication of verified batch items (ADR 0045). New tables, and one constraint of an existing
table relaxed; no column or row is removed.

- `publication_sources`: one check of a GitHub repository at a commit (`repository`, `repo_key`,
  `commit`, unique by key and commit), its `state` (`queued`, `confirmed`, `refused`), `reason` and
  `detail`, the licence QED recognised (`licence`, `licence_path`, `licence_blob`,
  `licence_sha256`), the notice (`notice_path`, `notice_text`, `notice_blob`), the number of files,
  the attempt under way (`check_id`; the reaper keeps `qed-run-<check_id>`), the one job that
  checks it (`check_job`) and `checked_at`.
- `publication_source_files`: the blob id of every `.lean` file of a confirmed check.
- `publication_source_jobs`: the `publish` jobs of a source; the latest says whether its check
  gave up.
- `batch_publications`: a batch item requested for publication from a source, the worker's
  `state` (`checking_source`, `source_refused`, `waiting`, `not_listable`, `published`), `reason`,
  `detail`, the public candidate and, once `published`, the public verification. Keyed by item and
  source; a unique index allows one publication per item that is not `source_refused`.
- `publication_records` (evidence; the worker appends, nobody updates): a published item's public
  verification, the private verification it carries, the source, and the `qed.publication/v1`
  record its log entry seals with that record's SHA-256. A private verification is published once.
- `verifications`: the unique constraint on `attestation_sha256` becomes a unique index on
  `(attestation_sha256, visibility)`, so the public verification of a publication carries the
  private one's attestation.
- `reported_credits`: contributors a client reported for a published item's public candidate,
  with the GitHub identity (`github:<login>`) where there is one, and the reporter.
- `reported_identity_claims`: a reported GitHub identity claimed by the account that signed in
  with that login, with GitHub's numeric ID.
- `publication_withdrawals`: a source's request to withdraw an item, and when the worker applied it.
- Writers: the site inserts into `publication_sources` (`repository`, `repo_key`, `commit`),
  `publication_source_jobs`, `batch_publications` (no `candidate_id` or `verification_id`),
  `publication_withdrawals` and `reported_identity_claims`, by column, and updates
  `batch_publications.requested_at` when a client asks again for an item refused for what GitHub
  showed; the worker writes the rest. New job kind `publish`; new candidate source `published-batches`.
- API: `POST /api/v1/verification-batches/{id}/publish` and `/withdraw`; batch items have
  `publication`; a theorem record has `reported_credit` and `published_from`; a verification has
  `publication`; a log entry has `seals`.

## 0403_module_records.sql (engine, 7 Dec 2026)

- New table `module_records` (`key`, `environment_id`, `environment_image`, `module`,
  `source_sha256`, `lean_sha256`, `imports`, `imports_digest`, `compiled_sha256`, `compiled_bytes`, `verification_id`,
  `attestation_sha256`, `step`, `status`, `visibility`, `owner_id`, `created_at`): a compiled
  challenge module that a QED run built and every counted kernel of that run replayed, under the key
  of ADR 0023. The bytes are in the blob store under `compiled_sha256`. `status` is
  `kernels_accepted` or `unchecked`: what the run's kernels did, nothing about axioms or `sorry`.
  One public record per key and one private record per key and owner (unique `(key, owner_id) nulls
  not distinct`); separate public and private indexes on the inputs, with the private index
  beginning at `owner_id`. Both use a generated 32-byte digest of the ordered imports, with
  the array also compared exactly. The `(key, compiled_sha256)` index serves distinct
  differing-digest range reads; an index on `verification_id` serves evidence.
  Writer: worker, insert only,
  after the transaction that records the verification. The site reads it.
- A pair's `build:challenge:<M>` step has new outputs: `module_key` (its key), and, when the run
  used a record instead of building, `reused_from` (the earlier attestation's SHA-256) and
  `reused_verification`; such a step has `sandbox: trusted` and the command
  `qed-verify reuse <key>`. `reuse_refused` says why a record was not used, and
  `unsealed_parts` lists files the build wrote besides `out.olean`. Challenge sources are staged
  in `in/challenge/c<k>`, one directory each, and a build mounts only its own.
- API: `GET /api/v1/modules/{key}`, `POST /api/v1/modules/find`,
  `GET /api/v1/modules/{key}/compiled` (the optional `verification_id` selects the exact record
  shown in `compiled.url`); a step in `GET /api/v1/verifications/{id}` has
  `reused_from`, and a theorem record has `reused_modules`. The batch-item evidence endpoint takes
  an optional `verification_id` to read the exact finished attempt, including the one a private
  module record names. MCP: `find_module`, `get_module`.

## 0006_engine_room_waits.sql (engine, 7 Dec 2026)

- New columns on `jobs`: `waiting_since` (when the job last went back to wait for room after a
  refusal; cleared by a claim), `room_waits` (refusals in the wait, for the backoff) and
  `room_waited_secs` (the time the refusals took: each refused step's wait and each backoff; never
  queue time). A wait uses no attempt. The worker ends a job if the next backoff would exhaust
  its wait budget.
- New trigger `jobs_room_wait_ends`: when a job ends (`done`, `failed`), or a run of it ends any
  other way (from `running` back to `queued` without a new refusal), its wait ends and the three
  columns are cleared.
- New table `room_readings` (`cost_class`, `full_since`, `why`, `qed_runs`, `read_at`,
  `fresh_until`): the worker's latest reading of the room, one row per cost class, written only by
  its room loop. The batch status reads a current reading of no room on the ready verify jobs of
  the class at request time. Nothing is written to a job, and no job ends for it.
- New partial indexes: `jobs_running_kind` on `kind` of running jobs, which each claim within the
  room the quotas leave counts; `jobs_waiting_for_room` on `waiting_since` of queued jobs. Writer:
  worker.
- New partial indexes: `jobs_ready_without_verify` on ready other work when at the verify budget,
  and `runs_running` on active runs for room measurements.

## 0314_native_learn.sql (native, 6 Dec 2026)

- New table `learners` (`id`, `account_id` or `guest_sha256`, `created_at`, `seen_at`): someone
  taking the course on `/learn`. A browser that has not signed in is known by the SHA-256 of a
  random secret in its HttpOnly cookie; signing in moves its rows to the account's learner.
- New tables `learner_episodes` (watched episodes), `learner_checks` (each proof sent, with the
  private native draft that checks it, the task's reference draft with `sorry`, the hash of the
  task's text and, once it finished, its outcome), `learner_solved` (the
  first solved check of each task) and `learner_quizzes` (passed module quizzes).
- New table `certificates` (`id`, eight characters of Crockford base 32; `account_id`, `course`,
  `part`, `holder`, `solved`, `total`, `tasks` with the log entry of each check, `ai_use`, the
  holder's own statement; `shown`, `toolchain`, `issued_at`, `revoked_at`). One per account,
  course and part.
- New identity `agent:qed-learn`: it owns the course's private drafts, so identical files share
  one verification. Nothing here writes a verdict; outcomes are read from the worker's
  verifications. Writer: site.

## 0109_web_search_words.sql (site, 6 Dec 2026)

- New materialized view `web_search_words` (`word`, `n`): each word of the names, titles and
  docstrings of listed public theorems that at least two of them use, with how many do, from
  weights A to C of `theorems.search`. Refreshed hourly with `web_usage_stats`.
  Search corrects misspelt words to these, and suggestions complete words from them. Indexes: the
  word in byte order (unique) and a trigram GiST index.
- New index `web_theorems_name_lower` on `lower(theorems.name)` for listed theorems: suggestions
  complete a Lean name in any letter case.

## 0313_native_discussions.sql (native, 6 Dec 2026)

- New table `discussions` (`id`, `theorem_id`, `author_id`, `title`, `created_at`, `updated_at`)
  and `discussion_comments` (`id`, `discussion_id`, `author_id`, `body`, `created_at`): what
  signed-in accounts write about a result. Titles up to 140 characters, comments up to 10,000; 30
  comments an hour per account. Nothing here touches a verdict. Writer: site.

## 0312_native_passkeys.sql (native, 6 Dec 2026)

- New table `passkeys` (`credential_id`, `identity_id`, `alg`, `public_key`, `sign_count`, `name`,
  `created_at`, `last_used_at`): a WebAuthn credential that signs in to an account. ES256 or
  EdDSA; at most 20 per account. The counter only moves forwards.
- New table `passkey_challenges` (`challenge`, `identity_id`, `expires_at`): a challenge QED
  handed out, for five minutes and one use; a registration's names its account. Writer: site.

## 0311_native_follows.sql (native, 6 Dec 2026)

- New table `follows` (`follower_id`, `handle`, `created_at`): an account follows a page at
  `/@handle`, another account or a GitHub owner. At most 1,000 per account. Home reads the results
  first verified in the past 30 days in the repositories of what it follows. Writer: site.

## 0310_native_sign_in.sql (native, 6 Dec 2026)

- New table `account_logins` (`provider`, `subject`, `identity_id`, `login`): a GitHub account that
  signs in to a QED account, keyed by GitHub's numeric ID. `login` is the last login seen.
- New table `account_emails` (`email`, `identity_id`, `verified_at`): an address proved with a code.
- New table `sign_in_codes` (`id`, `email`, `code_sha256`, `attempts`, `expires_at`, `used_at`): a
  salted hash of each six-digit code; ten minutes, five tries. Rows older than a day are deleted.
- New table `sign_in_pending` (`token_sha256`, what the sign-in proved, `claim_login`,
  `expires_at`): a sign-in waiting for its person to choose a handle; one hour.
- New table `owner_claims` (`login`, `identity_id`, `github_id`): a GitHub owner claimed by the
  account that signed in as it, after GitHub confirmed the ID. Writer of all five: site.
## 0005_engine_open.sql (engine, 6 Dec 2026)

- `theorems.status` gains `open`: the theorem's own proof is `sorry`, its statement has none, and
  the kernels accepted the declaration as the listing rule requires (`qed_core::listing`). Open
  statements are never counted as verified and never indexed. Writer: worker.
- New partial index `theorems_open` on `(last_verified_at desc, id desc)` for public open statements.

## 0108_web_explore.sql (site, 6 Dec 2026)

- New table `search_salts` (`day` primary key, `salt`): one random salt per UTC day. The site
  deletes every salt but today's.
- New table `search_visits` (`day`, `query_key`, `query`, `visitor`; primary key on the first
  two and `visitor`): a search on `/explore` that found a listed theorem, once per visitor and
  day. `visitor` is 16 bytes of SHA-256 over the day's salt, the client address and the user
  agent. Rows older than 8 days are deleted. Writer: site.
- New materialized view `web_usage_stats` (`name`, `used_by`, `used_recently`): listed theorems
  whose latest declaration uses each name, and those of them first verified in the last 30 days.
  Refreshed hourly. "Most used" and "Rising" read it.
- New materialized view `web_explore_stats` (`field`, `status`, `age`, `theorems`): listed theorems
  by field (`''` for all), status and age bucket (7, 30, 365 days, or 0). Refreshed with the other
  summaries. The counts beside the filters of `/explore` read it.

## 0004_engine_project_identity.sql (engine, 2 Dec 2026)

- `projects.repo_key` (text, unique when set): the repository a project is made from, as
  `github.com/owner/repo` (`qed_core::project::RepoId::key`). The worker and the site find a
  repository's project by this key and never by its slug (ADR 0004). Projects without a repository
  have none.
- Projects made before it are keyed from their GitHub URLs; when two have one repository, the older
  keeps the key.
- New repository projects are named `owner.repo` on GitHub, or the host label, path and 12 hex
  digits of the key's SHA-256 elsewhere, and their `name` is `owner/repo`. Existing slugs do not
  change.

## 0003_engine_listing.sql (engine, 2 Dec 2026)

- `declarations.kernels` (jsonb): for a passing run, each counting kernel step's name mapped to
  `accepted` or `declined` for this declaration. Empty for runs that did not pass.
- `theorems.status` may be `unchecked`: fewer kernels accepted it than the listing rule needs. Not
  listed, like `incomplete`.
- New table `statements` (`statement_sha256` primary key, `type_sha256`, `type_text`,
  `first_seen_at`): one row per distinct statement. Declarations refer to it by
  `statement_sha256`; "where else is this stated" is a lookup on `declarations.statement_sha256`.
- Declarations are written in batches of 5,000 rows with `unnest`.

## 0002_engine.sql (engine, 2 Dec 2026)

**New tables**

| Table | What it holds | Writer |
| --- | --- | --- |
| `identities` | People, organisations and agent configurations that own records. Separate from free-text provenance. Nothing writes it yet | site (sign-up, later) |
| `runs` | One run of the verifier: kind (`pair`, `project`), runner, state (`running`, `suspended`, `finished`, `abandoned`), environment, subject SHA-256, owner, visibility, result, the verification it sealed | worker |
| `run_steps` | Every step of a run as it happens: name, kind, command, image, sandbox, times, CPU, peak memory, exit code, signal, verdict, `counts`, reason, log digest and sizes, `truncated`, outputs (JSON) | worker |
| `run_log_chunks` | Live log of a running step; deleted when the step's log is stored | worker |
| `run_step_journal` | The attempts of a running or suspended run's steps that ended, by the SHA-256 of their step Job's identity, with the digests of their log and copy back in the staging bucket (ADR 0053); deleted once the run no longer runs | worker |
| `blobs` | Index of content-addressed objects (logs, attestations, exports): SHA-256, size, kind | worker |
| `signing_keys` | Published log signing keys: key id, base64 and PEM public key, retired time | worker |
| `log_head_anchors` | Each signed head's Rekor entry: URL, entry UUID, log index, integrated time, body, inclusion proof | worker |
| `witnesses` | Registered witness keys: key id, display name, URL, public key, `operated_by_qed`, revoked time | site (POST), worker CLI |
| `witness_runs` | Each signed witness submission, the QED verification it was compared with, its result and the agreement (`agree`, `partial`, `disagree`, `different_subject`, `no_qed_run`) with detail | site (POST `/api/v1/witness-runs`) |
| `provenance` | What a source says about a candidate (author, links, toolchain, its own claim), never a verdict | worker (ingest) |
| `catalogue_items` | A source's catalogue: problems, statements, reductions, steps, with parents and titles | none since ADR 0043 removed the importers; the rows stay |
| `source_cursors` | How far each source has been read (`repositories` for `QED_PROJECTS`) | worker |

**New columns**

| Table | Columns |
| --- | --- |
| `projects`, `builds`, `candidates`, `verifications`, `theorems` | `visibility` (`public` by default, or `private`); `owner_id` on projects, candidates, verifications |
| `candidates` | `attempts`, `cost_class` (`S`, `M`, `L`, `XL`); state may be `parked` |
| `verifications` | `kind`, `runner` (`qed` or a witness key id), `subject_sha256`, `run_id` |
| `environments` | `kernel_profile`, `reference_sha256`, `profile` (JSON) |
| `declarations` | `statement_sha256` (indexed) |
| `theorems` | `kind` (`declaration`, `pair`), `polarity` (`proof`, `disproof`), `statement_sha256` (indexed); status may be `incomplete` (uses `sorryAx`) |
| `jobs` | `lease_expires_at`, `idempotency_key` (unique when set), `max_attempts`, `finished_at`, `cost_class` |

The worker now also fills `theorems.title` (the first paragraph of the docstring, the author's words)
and `theorems.search`.

**JSON shapes**

- `verifications.attestation`: `qed.attestation/v3`, canonical JSON
  (`crates/qed-core/src/attestation.rs`). Top-level keys: `schema`, `attestation_sha256`, `subject`,
  `environment`, `tools`, `steps`, `evidence`, `claim`, `run`. `claim.kernels` maps each kernel
  step name (`kernel:lean-4.33.1`, `compare:comparator`, …) to its verdict (`ok`, `rejected`,
  `fault`, `skipped`, `not_applicable`). `steps[].counts` says whether the step decided the result.
- `verifications.kernels`: the same map as `claim.kernels`.
- `run_steps.outputs`: per step, for example the kernel's `from`, `version`, `binary_sha256`,
  `input` (`export`, `module` or `fresh`); the export's `sha256`, `bytes`, `declarations`.
- `witness_runs.submission`: `qed.witness-run/v1`: `{schema, witness, subject_sha256, attestation,
  declarations: [{name, kind, type_sha256, statement_sha256, axioms}], submitted_at}`; the
  signature is over `qed-witness-run/v1\n` + SHA-256 of the canonical payload.
- `log_head_anchors.inclusion_proof`: Rekor's own shape, `{logIndex, rootHash, treeSize, hashes: [hex], checkpoint}`.

**For the site**

- A private run is in the log by its hashes only; pages and the API must not show private rows.
- `qed_core::db::lookup::proved(pool, By::Statement | By::Type, sha256, limit)` answers "has this
  been proved already?" from public passing QED runs.
- Live run pages read `runs`, `run_steps` and `run_log_chunks`; finished logs are blobs
  (`sha256/<2>/<hex>`).

## 0309_candidate_inputs.sql

`candidates.input_generation` advances on a payload change. Verify jobs carry the generation
they were queued for, and each completed run records it in `verifications.candidate_input_generation`.
Generation zero covers existing rows and jobs. The worker checks the current candidate under a
row lock when recording the run. Comparisons against previous passes use the index on candidate,
input generation and finish time. The migration leaves existing sealed attestations intact.


## 0315_verification_batches.sql

Adds operator-provisioned verification clients, credential hashes, owner-scoped request batches and
items. Each item points to a private candidate and its existing verify job. The client row serializes
admission across replicas. A credential cannot authorize native drafts or a contributor claim. Reported contributors and source references are recorded on each item, separate from account ownership. No existing verdict or attestation changes.

## 0404_registry_artifact_allocations.sql

Adds the held artifact ledger of ADR 0042. It has one public scope and distinct owner scopes,
fenced writer leases, never-reused scoped allocation generations, exact provider version
receipts, byte checks and immutable selection rows. Each selection binds one scope and digest
to an independently checked allocation and exact version. The worker role appends evidence
and advances expired leases. The site and signer have no access. The verifier, API and current
artifact store do not use these tables.
