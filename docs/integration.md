# Integration

How the component branches were brought together on branch `integration` (pull request #30), what
conflicted, how each conflict was resolved, what was changed so that the parts work as one, and
what is left. 2 Dec 2026.

## Order and heads

| Step | Branch | Pull request | Head merged |
| --- | --- | --- | --- |
| 1 | `docs-ambition-scale` | #1 | `4c0abf8` |
| 2 | `docs-product-direction` | #4 | `f119ef7` |
| 3 | `engine` | none | `565528c` |
| 4 | `web` | #2 | `c3f9141` |
| 5 | `cd` | #3 | `b7ac9c7` |
| 6 | `trust` | #28 | `2f6b5ba` |
| 7 | `engine` again | none | `90de097` |

Every step is a merge commit (`git merge --no-ff`); nothing was rebased or squashed. The pull
request merges into `main` with the label `merge-commit` so that each component keeps its history.

## Conflicts and how each was resolved

**Steps 1 and 2, the docs.** No conflicts; #4 is stacked on #1.

**Step 3, engine.** No textual conflicts. One clash of meaning: two ADRs numbered 0001. The owner
accepted `0001-model-reviews.md` and `0002-dois.md` (#4), and other docs cite them by number, so the
engine's `0001-verification.md` became `0003-verification.md`; its references in
`docs/verification.md`, `crates/qed-worker/src/pisa.rs` and `docs/engine-status.md` follow. Its
open point about AGENTS.md's Checking row is closed: #1 changed that row.

**Step 4, web.**

- `crates/qed-core/Cargo.toml`: the engine's dependency list, which holds every crate the web's
  `read` module needs (`sqlx`, `chrono`, `uuid`).
- `Cargo.lock`: the union of both sides' `[[package]]` entries, then `cargo update --workspace`, so
  each side keeps its pins and cargo resolves the rest. Every entry is in use (434).

**Step 5, cd.**

- `.gitignore`: both lines (`/.dev-db` from web, `/.tools` from cd).
- `crates/qed-{verify,worker,web}/Cargo.toml`: the engine's and web's dependencies and
  descriptions, with cd's `publish = false`.
- `crates/qed-{verify,worker,web}/src/main.rs`: the real command lines of the engine and the web,
  each answering `--version` (and `-V`) with cd's `BuildInfo` line before parsing anything, as
  `scripts/smoke-image.sh` expects (`<binary> <version> <commit> <tag>`).
- `deploy/worker/Dockerfile` (add/add): cd's. It checks `QED_COMMIT` and `QED_TAG`, builds both
  binaries and runs as 65532 on distroless. The engine's `deploy/verify` and `deploy/lean` stay.
- `AGENTS.md` and `deny.toml` merged without conflict (cd's Layout and Commands rows; the two
  `deny.toml` files were the same).

**Step 6, trust.** `deny.toml` (add/add): the web's file with trust's dated ignore of
RUSTSEC-2026-0543 (chrono, #29). `Cargo.lock`: union, then cargo, as in step 4.

**Step 7, engine 90de097** (dependency fetch, environment replay, statements table, no `unwrap`).
No conflicts. Its new commands take `Command`'s default, so they carry the stage the pipeline sets.

## What was changed so that the parts work together

| Commit | What |
| --- | --- |
| `build(web): take the image's commit and tag…` | The MCP `server.json` version (web's `build.rs`) reads cd's `QED_COMMIT` and the time in `QED_TAG`; an image build has no git history |
| `build: keep one dependency set in the workspace` | Every crate takes its dependencies from `[workspace.dependencies]`; the site adds the axum features it needs |
| `feat: run with the settings stubbi/cloud sets` | The names below; `GET /api/v1/version`; `GET /doi/{doi}` |
| `fix(web): leave private theorems and projects out…`, `fix(web): show private records nowhere…` | `visibility` everywhere, migration `0105_web_visibility.sql`, `tests/visibility.rs` |
| `feat(web): read runs, logs, witnesses and verdicts from the engine` | Run pages, live runs, kernel strips, statuses, keys, anchors, witness POST, statement hash |
| `feat: wire DOIs and model reviews in, off by default` | The worker's trust loop and ports; DOI and reviews on theorem records; `tests/trust.rs` |
| `fix(web): queue submitted repositories in the worker's format` | Submissions the worker can run |
| `build(deps): move to kube 5 and object_store 0.14…` | Five of the eight advisories `cargo deny` reported |
| `test(ci): hold the verifier image back by name…` | The pipeline tests with `deploy/verify` present |
| `ci: keep scheduled jobs under 500 Actions minutes…` | Event-driven merge train, slower production check, a budget test |
| `docs(deploy): give the merge train an App installed on stubbi/qed only` | Owner step for a QED-only merge train App |

### Configuration names (stubbi/cloud `deploy/apps/qed`, branch `qed-held`)

| Name | Read by | Before |
| --- | --- | --- |
| `QED_BASE_URL` | web, DOIs | `QED_ORIGIN` |
| `QED_HTTP` | web (public listener), worker (`/healthz`) | `QED_BIND` (web); none (worker) |
| `QED_METRICS` | web (`/metrics` and `/internal/*`, then not on the public port), worker | none (web); `QED_METRICS_ADDR` |
| `QED_SECRET` | web: the salt for client addresses and the `/internal/*` token are derived from it | not read |
| `QED_ARTIFACTS_BUCKET`, `_ENDPOINT`, `_REGION`, with `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` | worker (writes), web (reads step logs) | `QED_BLOB_BUCKET`, … (worker only) |
| `QED_LOG_SIGNING_KEY_FILE` (PKCS#8 PEM) | worker | `QED_LOG_KEY` (base64 seed), still read for local runs |
| `QED_REKOR_URL` | worker | same |
| `QED_VERIFY_NAMESPACE`, `QED_VERIFY_RUNTIME_CLASS` (default `gvisor-qed`), `QED_VERIFY_IMAGE` | worker | `QED_NAMESPACE`, `QED_RUNTIME_CLASS` (`gvisor-lean`) |
| `PGSSLMODE`, `PGSSLROOTCERT` | sqlx reads them before the URL (`sqlx-postgres` 0.8.6, `parse_from_url`), so `verify-full` against CloudNativePG's CA works | |
| `/healthz` | web (database ping), worker | web had it; worker only on the metrics port |
| pod label `qed.so/step` | step pods: `fetch` (a step with network), `build`, `replay` | `qed.so/network: fetch|none` |

`qed-worker serve` applies the migrations before it takes jobs, since nothing else in the cluster
does. Inside a cluster the executor defaults to `kube`, so a local sandbox never runs submitted code
in the worker's own pod. The site treats `https://qed.so` as production even without `QED_ENV`,
because production refuses fixtures and the published development log key.

### Migrations

`0001` is byte-identical to `main` (`git diff origin/main -- migrations/0001_registry.sql` is empty),
so sqlx's checksum of the one shipped file is unchanged. All files apply in order on a fresh
Postgres 16, by `psql` one by one and by `qed-worker migrate`: 1, 2, 3, 101, 102, 103, 104, 105, 201,
202. `0105_web_visibility.sql` is new: it rebuilds the web's summary views over public rows. It is
a new file because agents' databases have applied `0103`, whose checksum would otherwise change.

### The web on the engine's data

- Steps from `run_steps`, a running step's output from `run_log_chunks`, finished logs from the
  blob store by SHA-256. The readers of tables that never existed (`verification_steps`,
  `verification_step_logs`) are gone; fixtures keep their steps in the attestation.
- `/v/{id}` takes a run id too: a run that is not sealed is shown and followed by server-sent
  events; once sealed it redirects to its verification. The submission page links a run in
  progress.
- Kernel strips read the engine's step names (`kernel:lean-default`, `kernel:lean-4.33.1`), `ok`,
  `fault` and `not_applicable`, prefer a counted kernel over an advisory one of the same kind,
  mark advisory kernels, leave the comparator out of the strip, and lay each theorem's own
  `declarations.kernels` over the run's: a kernel that declined a conditional theorem's axiom is
  shown as declined.
- `incomplete` and `unchecked` are worded on pages, the API and MCP and never listed.
- Heads verify against the keys in `signing_keys` (base64 signatures) and show their Rekor entry
  from `log_head_anchors`.
- `POST /api/v1/witness-runs` stores runs through `qed_core::db::witness::submit`; the run page
  shows the engine's agreement.
- "Already proved?" matches `statement_sha256` first (same type about the same definitions), then
  the type hash, then text. Theorem records carry `statement_sha256`.

### Trust, off by default

The worker builds `DoiService` and `ReviewService` from their settings and runs them only when
`QED_DOI_ENABLED` or `QED_REVIEWS_ENABLED` is `true`. docs/dois.md and docs/reviews.md say what is
built and what is not. Theorem pages carry the DOI in the rail, BibTeX, JSON-LD `identifier` and
`DC.identifier`, with no `citation_*` tags (ADR 0002; trust's docs said `citation_doi`, which the
ADR's last revision replaced). Model reviews sit beside the status as opinions.

### Submissions

The site wrote jobs the worker cannot run (`{"candidate_id"}` where it reads `{"candidate"}`, and
candidates without a `spec`). A submitted repository now gets the worker's formats and a project of
its own named `{owner}-{repo}`. A challenge and a solution pasted as text are refused with
`not_supported`: the worker's pair spec names the target theorem and its module, which two files do
not say.

## Changes for stubbi/cloud

Where cloud's manifests and the app disagree and cloud's choice is the one to change:

1. **Step pods and RBAC.** The engine's `KubeExecutor` creates Pods; cloud's Role in `qed-verify`
   allows creating Jobs and only reading Pods. The executor also pins step pods to the
   orchestrator's node with `nodeName` and a shared PersistentVolumeClaim, while `gvisor-qed`
   schedules them on the QED Lean pool, and nothing implements the `collect` step that cloud's
   policies expect. This needs one design between the engine and cloud (see "What remains").
2. **`QED_ENV=production`** on qed-web: the app now treats `https://qed.so` as production, but the
   setting also turns on JSON logs.
3. **Metric names.** Cloud's `qed-rules.yaml` expects `qed_queue_jobs{state}`,
   `qed_queue_oldest_queued_seconds`, `qed_jobs_finished_total{outcome}`,
   `qed_verifications_total{outcome}` and `qed_log_head_signed_timestamp_seconds`. The worker
   exports `qed_jobs{kind,state}`, `qed_runs_total{result}`, `qed_run_seconds`,
   `qed_step_seconds{kind,verdict}` and `qed_log_head_seq` (docs/operations.md). Cloud should use
   the worker's names; the worker should add the age of the oldest queued job and the time of the
   last signed head.
4. **`QED_IMAGE_WEB`, `QED_IMAGE_WORKER`, `QED_IMAGE_VERIFY`** on qed-web, for
   `GET /api/v1/version` (docs/deployment.md).
5. **Environments for the worker.** The worker reads `env-*.json` and reference files from
   `QED_ENVIRONMENTS` (`/opt/qed/environments`); neither the worker image nor cloud provides them.
6. **Egress and secrets when trust is turned on:** the worker to `api.datacite.org`,
   `api.anthropic.com` and `api.openai.com` on 443, and the items `qed-datacite`, `qed-anthropic`,
   `qed-openai`.
7. **Memory.** qed-web renders preview images with resvg and is limited to 256 MiB; nothing has
   measured its peak.

## cargo deny

Licences, bans and sources pass. With the advisory database of 2 Dec 2026, `advisories` reported
eight; five are fixed by moving to kube 5.2 (with k8s-openapi 0.29) and object_store 0.14 and by
`pin-project-lite` 0.2.19 (the yanked 0.2.18). Three remain, each needing a decision:

| Advisory | Crate | Where from | Note |
| --- | --- | --- | --- |
| RUSTSEC-2026-0620 | curve25519-dalek 4.1.3 | ed25519-dalek 2 | The AVX-512 backend of 4.x is selected only in nightly builds; CI and the images use stable. Fixed by ed25519-dalek 3 (curve25519-dalek 5) |
| RUSTSEC-2026-0542 | humantime 2.4.0 (unmaintained) | object_store 0.14.2, the newest | Same cause as chrono (#29) |
| RUSTSEC-2026-0374 | basic-toml 0.1.10 (unmaintained) | askama_derive 0.16.1, at compile time | No release of askama drops it |

## Checks

| Check | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo clippy --all-targets -- -D warnings` | clean |
| `cargo test --all` against Postgres 16, one crate at a time | 29 test binaries, 257 tests pass; the 49 attacks skip without `QED_TEST_ENV` |
| the attack corpus, `QED_TEST_ENV` = the v4.33.1 core environment, one test at a time | 49 of 49 end non-pass with the reason each test names (408 s) |
| `cargo deny check` (cargo-deny 0.18.9, advisory database of 2 Dec 2026, offline) | licences, bans, sources ok; advisories: the three above |
| pipeline tests (`scripts/tests`) | 87 pass |
| mutation check (`scripts/tests/mutate.py`) | 37 of 37 caught |
| actionlint 1.7.12, zizmor 1.33.1 (offline) | no findings |

## End to end, on one machine

Postgres 16 with a fresh database; `qed-worker migrate`; the engine's demo project (Lean v4.36.0,
six kernels) and a renamed copy marked private, both submitted with `qed-worker submit-project`;
the attack corpus's good pair queued in the engine's format on v4.36.0 and on v4.33.1; `qed-worker
drain` with one job at a time; `sign-head`, `verify-log`; then qed-web on its own ports.

- The demo project: 5 verified, `Demo.uses_axiom` conditional on `Demo.big` with con-leche and
  con-ron declined, `Demo.todo` incomplete and not listed. The pair on v4.33.1: verified, with
  Lean's kernel and lean4lean counted and the v4.36 kernels advisory.
- The site, the API and MCP show them with their run pages (steps from `run_steps`, logs from the
  blob store), log entries, a head whose signature checks out against the published key, and its
  anchor. `find_statement` with a statement hash answers "Yes".
- The private project: its project, theorem, run and verification pages and API records answer
  404; it is in no list, search, sitemap, feed, export or MCP answer, and its log entry shows
  "Private run" with no verification id. The same statement finds only the public theorem.
- `GET /api/v1/version` answers; `/metrics` answers on the metrics port and 404 on the public port.

The pair on v4.36.0 failed: every kernel accepted, and `lake comparator`, which counts on v4.36.0,
rejected with `Const not found in challenge 'semiOutParam'` (see "What remains").

## What remains

- **Pairs on v4.36.0 fail** at the comparator (above). The engine lists this error for v4.33.1,
  where the comparator is advisory; on v4.36.0 it decides, so every pair there fails. Engine work.
- **A repository's project name** (engine `ingest::git_repo::project_of`) is its last path
  segment, and `upsert_project` updates on that slug: a submitted `https://github.com/anyone/mathlib`
  would list its theorems under `/p/mathlib` with Mathlib's repository URL. The site's own
  submissions now use `{owner}-{repo}`; the worker's `submit-project` and ingest adapters do not.
- **The Kubernetes executor** cannot run under cloud's policies (cloud change 1). Until one design
  exists, the cluster cannot verify anything.
- **The verifier image** is in `NOT_PUBLISHED` (scripts/tests/test_pipeline.py) until it joins the
  pipeline as docs/deployment.md describes.
- **Pair submissions** from the site, the API and MCP are refused until the worker can derive a
  pair's target from two files.
- **The three advisories** above.
- **CI on this pull request** did not start: the repository's only runs are cd's, the last at 15:42
  UTC. The integrated workspace has not been through GitHub's CI, so neither the cargo cache
  (restored by `Cargo.lock`'s hash, written only by a push to `main`, which has not happened yet)
  nor a CI duration could be measured.
- Engine-side items the integration did not touch: `theorems.first_verified_at` is set when an
  `incomplete` theorem is first recorded, so a theorem that later passes shows its earlier date;
  a witness run may be compared with a private verification of the same subject.
- Migration `0001`'s comments name a catalogue; the file cannot change without changing its
  checksum, so the comment stays until the repository goes public.
