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

`qed-worker migrate`, run as the database owner by a Job before a release's pods start, applies
the migrations; the services wait for them (ADR 0016). Inside a cluster the executor defaults to `kube`, so a local sandbox never runs submitted code
in the worker's own pod. The site treats `https://qedsquare.com` as production even without `QED_ENV`,
because production refuses fixtures and the published development log key.

### Migrations

`0001` is byte-identical to `main` (`git diff origin/main -- migrations/0001_registry.sql` is empty),
so sqlx's checksum of the one shipped file is unchanged. All files apply in order on a fresh
Postgres 16, by `psql` one by one and by `qed-worker migrate`: 1, 2, 3, 101, 102, 103, 104, 105, 201,
202. `0105_web_visibility.sql` is new: it rebuilds the web's summary views over public rows. It is
a new file because agents' databases have applied `0103`, whose checksum would otherwise change.
`0004_engine_project_identity.sql` (fix 2 below) came later. sqlx applies it on a fresh database
and on one that applied 0101 to 0202 before it existed (`a_database_migrated_before_0004_takes_it`).

### The web on the engine's data

- Steps from `run_steps`, a running step's output from `run_log_chunks`, finished logs from the
  blob store by SHA-256. The readers of tables that never existed (`verification_steps`,
  `verification_step_logs`) are gone; fixtures keep their steps in the attestation.
- `/runs/{id}` takes a run id too: a run that is not sealed is shown and followed by server-sent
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
its own, named as ADR 0004 says. A challenge and a solution pasted as text are refused with
`not_supported`: the worker's pair spec names the target theorem and its module, which two files do
not say.

## Changes for stubbi/cloud

Where cloud's manifests and the app disagree and cloud's choice is the one to change:

1. **Verification Jobs** (`docs/verification.md`, "Kubernetes"). The worker creates one Job per
   step and `collect` Jobs that move files through the artifacts bucket by pre-signed URLs. The
   Role in `qed-verify` needs no change: the executor uses Jobs and claims (create, get, list,
   delete), pods (get, list), `pods/log` (get) and events (list). The admission policy needs no
   change. What cloud changes:
   - `networkpolicy-verify.yaml`, `fetch`: `lakecache.blob.core.windows.net`, Mathlib's cache host,
     can go (round 2, ADR 0005: no run fetches a build cache); the git hosts stay.
   - `networkpolicy-verify.yaml`, `qed-verify-collect`: no ingress. Egress to kube-dns for the
     name `nbg1.your-objectstorage.com` (port 53, UDP and TCP), and `toFQDNs`
     `nbg1.your-objectstorage.com` on 443. `fetch`, `build` and `replay` stay as they are.
   - `networkpolicy-qed.yaml`, `qed-worker`: the egress to `qed-verify` on 8080 goes; the worker
     reaches nothing in `qed-verify` (it already reaches the API server and the bucket host).
   - `worker.yaml`: a volume `work` (`emptyDir`, `sizeLimit: 20Gi`) mounted at
     `/var/lib/qed/work`, with `QED_WORK_ROOT=/var/lib/qed/work` and an `ephemeral-storage`
     request and limit to match. The work root may not be under `/tmp`: a step's own `/tmp` is an
     `emptyDir`, and the run's mounts must not sit inside it. `QED_EXECUTOR=kube` is the default
     in a cluster. Optional, with these defaults: `QED_VERIFY_POOL=sciencehub.sh/pool=qed-lean`,
     `QED_VERIFY_PRIORITY_CLASS=qed-verify`, `QED_VERIFY_VOLUME_SIZE=20Gi`,
     `QED_VERIFY_STORAGE_CLASS` (the cluster's default class when unset), `QED_STEP_MEMORY=14Gi`
     (the LimitRange allows 16Gi), `QED_STEP_CPU=1`, `QED_VERIFY_MAX_OUTPUT_BYTES=4294967296`.
   - `QED_VERIFY_IMAGE` and the ConfigMap `qed-verify-image`: `ghcr.io/stubbi/qed-verify` by
     digest, from this repository's `deploy/verify/Dockerfile` (`/usr/local/bin/qed-verify` with
     `collect`, and `/bin/sh` for steps that write their standard output to a file). It is not
     published yet (`NOT_PUBLISHED` in `scripts/tests/test_pipeline.py`). Environment images
     (`qed-verify-env-<id>`) are other images: the policy's parameter must become a list before
     they run.
   - The bucket `qed-so-artifacts` keeps expiring `tmp/` after seven days; staged files live under
     `tmp/runs/<run id>/`.
   - `README.md`, "Verification Jobs": `collect` reaches the bucket host only and runs only
     `qed-verify collect`; the TODO about the step split goes.
   - Quotas: one claim per running run (8 and 200Gi allow eight runs at 20Gi), one step Job at a
     time per run, `collect` pods at 250m CPU and 512Mi, with an `emptyDir` and an
     `ephemeral-storage` limit of 4,608Mi each. No change needed.
   - A test for cloud: `scripts/cloud/qed-pods.test.mjs` here runs the pods this executor makes
     through `scripts/admission.mjs` and Pod Security `restricted` (see "Fixes after the
     integration", 3).
2. **`QED_ENV=production`** on qed-web: the app now treats `https://qedsquare.com` as production, but the
   setting also turns on JSON logs.
3. **Metric names.** The worker exports `qed_jobs{kind,state}` for enabled cost classes,
   `qed_queue_oldest_queued_seconds` for the oldest job that is ready to run, and
   `qed_log_head_signed_timestamp_seconds` for the last stored signed head.
   `qed_log_oldest_unsigned_timestamp_seconds` identifies the oldest entry still awaiting
   signing. Check `qed_queue_snapshot_unixtime_seconds` for freshness before using these gauges.
   The worker also exports `qed_runs_total{result}`, `qed_run_seconds`,
   `qed_step_seconds{kind,verdict}` and `qed_log_head_seq` (docs/operations.md).
4. **`QED_IMAGE_WEB`, `QED_IMAGE_WORKER`, `QED_IMAGE_VERIFY`** on qed-web, for
   `GET /api/v1/version` (docs/deployment.md).
5. **Environments for the worker.** The worker reads `env-*.json` and reference files from
   `QED_ENVIRONMENTS` (`/opt/qed/environments`); neither the worker image nor cloud provides them.
6. **Egress and secrets when trust is turned on:** the worker to `api.datacite.org`,
   `api.anthropic.com` and `api.openai.com` on 443, and the items `qed-datacite`, `qed-anthropic`,
   `qed-openai`.
7. **Memory.** qed-web renders preview images with resvg and is limited to 256 MiB; nothing has
   measured its peak.
8. **qed-web reads `lean-toolchain` at submission** (round 1, `de9b1da`): egress on 443 to
   `raw.githubusercontent.com`, `gitlab.com`, `codeberg.org`, `git.sr.ht` and `bitbucket.org`, and
   kube-dns for those names. It follows up to three redirects; a host it cannot reach makes a
   submission answer 503 `unavailable`, never a guess.
9. **Environment files and images need the round 1 `qed-export`** (`e4cfeae`): the export step
   runs `qed-export --describe-out`, which the earlier exporter does not have, so every
   environment's `export` tool and the verify image must be rebuilt from
   `deploy/lean/qed-export/`. The export bytes are unchanged on v4.33.1 and v4.36.0.
10. **Sweeps** (`9a096cc`): optional `QED_SWEEP_SAMPLE_SECS` (86400) and `QED_SWEEP_SAMPLE_SIZE`
    (20) on qed-worker. No new egress.
11. **Witness machines** (`81c02e6`): a local fetch step needs `slirp4netns` beside bubblewrap;
    without it every project run faults at `fetch:source`.

## cargo deny

Licences, bans and sources pass. With the advisory database of 2 Dec 2026, `advisories` reported
eight; five are fixed by moving to kube 5.2 (with k8s-openapi 0.29) and object_store 0.14 and by
`pin-project-lite` 0.2.19 (the yanked 0.2.18). RUSTSEC-2026-0620 (curve25519-dalek 4.1.3, through
ed25519-dalek 2) is fixed by ed25519-dalek 3.0.0 with curve25519-dalek 5.1.0; see "Fixes after the
integration". Two remain, each needing a decision; cargo-deny 0.22.2 does not fail on them, since
neither crate is a direct dependency:

| Advisory | Crate | Where from | Note |
| --- | --- | --- | --- |
| RUSTSEC-2026-0542 | humantime 2.4.0 (unmaintained) | object_store 0.14.2, the newest | Same cause as chrono (#29) |
| RUSTSEC-2026-0374 | basic-toml 0.1.10 (unmaintained) | askama_derive 0.16.1, at compile time | No release of askama drops it |

## Fixes after the integration

Each fix is a commit of its own on this branch, pushed when it passed. Rust 1.100.1 throughout
(`rust-toolchain.toml`), Postgres 16 under `/tmp` for the database tests.

### CI

CI does run on this pull request; the runs API's `branch=integration` filter lagged, and the
repository-wide list shows each run within a minute of its push. Run 46939049891 on `3d1c291`
failed in two jobs:

| Job | Cause | Fix |
| --- | --- | --- |
| rust | clippy 1.100.1: `unreachable expression` at `crates/qed-web/src/lib.rs:245` (an empty match on `Infallible`); local builds used 1.97.0 | `47b640b`: an irrefutable `let Ok(r)`. `b491a7a`: `rust-toolchain.toml` pins 1.100.1 with rustfmt and clippy; `test_local_builds_use_the_compiler_ci_uses` fails when it differs from ci.yaml's `RUST_VERSION`, with a mutation for it |
| pipeline | hadolint on `deploy/verify/Dockerfile`: DL3008 (:20, :47), SC2086 and DL4006 (:25), DL3003 (:36) | `624cdf6`: packages pinned to the versions of the base digest's snapshot (`20261123T000000Z`), apt reads that snapshot, the build stops when `DEBIAN_SNAPSHOT` is not the base's; bash with `-euo pipefail`; quoted expansions; `WORKDIR` for lean4lean |

`722d2b5` makes `scripts/install-ci-tools.sh` work with a relative `TOOLS_DIR`, as AGENTS.md's
command uses it. Run 46942980096 on `624cdf6`: pipeline, image (web) and image (worker) pass; rust
passes fmt, clippy and tests and fails only at `cargo deny`, on RUSTSEC-2026-0620 (fix 5 below).
Run 46948852955 on `1b79051` passed every job. Run 46954650435 on `7a70a61` failed in rust:
since that commit a database test fails instead of skipping when its set-up fails, which exposed
a race. Test schemas of one database set up in parallel each ran `create extension if not exists
pg_trgm`, and two of those collide on `pg_extension`'s unique index. `9caf2bd` serializes it with
the advisory lock qed-doi's and qed-review's tests already take;
`many_test_schemas_set_up_at_once_on_a_new_database` sets up 16 schemas at once on a new database
and failed on each of three runs without the lock, and passed five of five with it. Run
46958835094 on `9caf2bd` passed every job.

| Command | Result |
| --- | --- |
| `cargo clippy --all-targets --locked -- -D warnings` (1.100.1) | clean |
| `hadolint deploy/*/Dockerfile` (2.14.0, as CI installs it) | clean |
| `shellcheck scripts/*.sh scripts/tests/fakes/curl`; `actionlint` | clean |
| pipeline tests; `scripts/tests/mutate.py` | 88 pass; 38 of 38 mutations caught |
| the verify image's apt steps, in a root filesystem of the pinned amd64 layer (`bwrap`), apt over HTTPS through the session proxy for this test only | the sources rewrite gives two snapshot entries; a wrong `DEBIAN_SNAPSHOT` stops the stage; both `apt-get install` lines install exactly the pinned versions from the signed snapshot |
| `cargo test -p <crate> --locked` for each crate (1.100.1, Postgres 16) | 257 pass |

### 1. Pairs on v4.36.0 failed at `lake comparator` (`07f97fa`)

The comparator seeds its comparison with the kernel's primitives (`primitiveTargets` in v4.36.0's
`Lake/CLI/Check.lean`, lines 474 to 507, read by `compareAt` in `Lake/Check/Compare.lean`).
QED's `--also` list (`COMPARATOR_PRIMITIVES`) lacked `semiOutParam`, so the challenge export never
had it and every pair failed. On v4.33.1 the same error was hidden: the comparator is advisory
there. Past that, the comparator stopped with `permission denied (error code: 13)` when it wrote
each kernel's configuration to a temporary file, because the sandbox's `/tmp` belongs to root; the
step now has a writable `TMPDIR` of its own. `Const not found in challenge` is now a fault: every
name the comparator looks up in the challenge comes from the challenge itself or from that list.

| Command | Result |
| --- | --- |
| `QED_TEST_ENV=…/env-test-v4.36.0-core.json cargo test -p qed-verify --test attacks -- --test-threads=1`, before the fix | `good_proof_passes_with_every_counted_kernel` fails: `compare:comparator: error: Const not found in challenge 'semiOutParam'` |
| the same with the fix | 51 of 51 in 377 s: the 49 of the corpus, `good_proof_passes_the_comparator`, `comparator_primitives_cover_the_toolchains_list` |
| `QED_TEST_ENV=…/env-test-v4.33.1-core.json`, the same command | 51 of 51 in 324 s; the advisory comparator now accepts the good pair too |
| `cargo test -p qed-verify --lib` | 18 pass, `comparator_exit_codes` among them |

### 2. Project names could be claimed

ADR 0004. A project's identity is its repository (`projects.repo_key`, migration 0004); the worker's
ingest, `submit-project`, the catalogue and release-tag commands and the site's submissions all go
through `registry::ensure_project`, which finds a repository's project by that key and never updates
another project's row. New repository projects are named `owner.repo` on GitHub, or host label,
path and 12 hex digits of the key's SHA-256 elsewhere; registered names (`mathlib`) cannot have
either form. The pattern is the owner-scoped one of GitHub, Hugging Face and Reservoir.

| Command | Result |
| --- | --- |
| `cargo test -p qed-worker --test project_names`, written against the old `ProjectInfo` before the change | fails: `https://github.com/anyone/mathlib joined Mathlib's project` |
| the same after the change | 4 pass: the takeover by `anyone/mathlib`, `leanprover/community-mathlib4` and a GitLab copy; one repository under any spelling of its URL is one project; a registered name held by another repository is refused; eight concurrent stores of one new repository make one project |
| `cargo test -p qed-web --test project_names` | passes: the API's submissions of `anyone/mathlib` and `leanprover/community-mathlib4` get projects of their own, `/p/mathlib` is byte for byte the same page, and `LeanProver-Community/Mathlib4.git` lands in `mathlib` |
| `cargo test -p qed-core` (`project::`, `db::registry::`), Postgres 16 | 8 new pass, among them the migration's backfill against `RepoId` and a database that applied 0101 to 0202 before 0004 |

### 3. The Kubernetes executor

The executor runs one Job per step in `qed-verify` and allocates one volume per run. The
`collect` Jobs move files through the artifacts bucket with pre-signed URLs for exactly the
objects involved. Each URL covers the collector Job deadline plus one minute, 26 minutes with the
production settings. The worker reads the exit code from the container status and records each
failure as a fault. It uses deletion, a TTL and a reaper for cleanup. See "Kubernetes" in
`docs/verification.md` and change 1 under "Changes for stubbi/cloud".

| Command | Result |
| --- | --- |
| `cargo test -p qed-verify --lib` (`transfer::`, `collect::`) | 8 new pass: a tree crosses as it is without following links, paths outside the allowed ones and forged archives are refused for their own reasons, limits hold on both sides, a diff applies, a step's output is placed, a plan or archive that is not the named one is refused |
| `cargo test -p qed-worker --lib kube` | 13 pass: the Job specs (pool, toleration, token, volumes, labels, deadlines, TTL), the status-to-outcome mapping, and against the fake cluster: inputs in and outputs back, read-only inputs stay unchanged, nothing beside a step's output is writable, outputs over the limit fault the step, a failed step keeps its exit code, finishing deletes the volume and staged files, the reaper removes only what ended runs left |
| `QED_TEST_ENV=…/env-test-v4.36.0-core.json cargo test -p qed-worker --lib the_good_pair` | passes: 14 steps, 11 as Jobs, 27 Jobs in all; the six kernels and the comparator accept |
| the same with `env-test-v4.33.1-core.json` | passes: 15 steps, 12 as Jobs, 27 Jobs in all |
| `QED_RENDER_PODS_TO=/tmp/qed-pods cargo test -p qed-worker --lib render_pods`, then in a scratch copy of cloud-qed (`25d8ca6`, branch `qed-held`) at `/tmp/qed-admission`: `PODS=/tmp/qed-pods node --test scripts/qed-pods.test.mjs` | 5 of 5: the seven rendered pods (fetch, build, replay, collect) are admitted by `qed-verify-sandboxed` as cel-go evaluates it; six broken variants of each are refused; each meets Pod Security `restricted`; the Role covers every verb the executor uses |

### 4. `first_verified_at` and witness comparisons

`theorems.first_verified_at` is set by the first run that lists a theorem verified or conditional;
an incomplete or unchecked run never sets it, and no later run moves it. Rows written before this
change are not repaired: nothing records which run first listed them, and production has none. A
witness run is compared with QED's latest public run of the subject only; with only a private run
it is recorded as `no_qed_run`, with no verification and no agreement.

| Command | Result |
| --- | --- |
| `cargo test -p qed-core --lib first_verified`, before the change | fails: `incomplete is not verified` (the date was set) |
| the same after it | passes: incomplete and unchecked leave it empty, verified sets it, later incomplete and conditional runs keep it, conditional first sets it |
| `cargo test -p qed-core --lib never_compared`, before the change | fails: `compared with a private run` |
| the same after it | passes: `no_qed_run` with a private run only; with a public run and a newer private one, the public one is compared |

### 5. RUSTSEC-2026-0620: ed25519-dalek 3 (`18a66fa`)

ed25519-dalek 3.0.0 with curve25519-dalek 5.1.0 replaces 2.2.0 and 4.1.3. The advisory covers
curve25519-dalek 1.1.0 to 5.0.0. Keys are made from a 32-byte seed from `rand_core`'s `OsRng`
(ed25519-dalek 3 takes `rand_core` 0.10), and Ed25519ph takes ed25519-dalek's own `Sha512`.
`a_head_signed_with_ed25519_dalek_2_still_verifies` holds a key, a head, its signature, its
Ed25519ph signature and a message signature made with 2.2.0 and checked with OpenSSL 3
(`openssl pkeyutl -verify -rawin`). With 3.0.0 the old head verifies, the key has the same id,
PEM and base64 form, and signing gives the same bytes.

| Command | Result |
| --- | --- |
| `cargo test -p qed-core --lib log::` on 2.2.0, before the change | 8 pass, the new test among them |
| `cargo test -p qed-core --lib` on 3.0.0 | 60 pass |
| `cargo clippy --all-targets --locked -- -D warnings` | clean |
| `cargo deny --locked check` (cargo-deny 0.22.2, advisory database of 2 Dec 2026), `deny.toml` unchanged | advisories, bans, licences, sources ok |
| `cargo test -p <crate> --locked` for each crate, Postgres 16 | qed-core 60, qed-verify 69, qed-worker 20, qed-doi 45, qed-review 41, qed-web 26: 261 pass |

### At `c4c9c96`

| Check | Result |
| --- | --- |
| CI run 46961941109 | every job passes: rust (fmt, clippy, tests, cargo deny on 1.100.1), pipeline, image (web), image (worker) |
| the attack corpus, `QED_TEST_ENV` = the v4.36.0 core environment | 51 of 51 in 326 s |
| the same on v4.33.1 | 51 of 51 in 277 s |
| `cargo test -p <crate> --locked` for each crate, Postgres 16 | qed-core 71, qed-verify 77, qed-worker 34, qed-doi 45, qed-review 41, qed-web 27: 295 pass |
| `cargo deny --locked check` (0.22.2) | advisories, bans, licences, sources ok |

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
rejected with `Const not found in challenge 'semiOutParam'`. `07f97fa` fixes it (see "Fixes after
the integration"); the attack corpus passes the good pair on v4.36.0, and this end-to-end run
through the worker has not been repeated.

## Round 1 fixes (experience)

Branch `fix-experience`, from `60bb558`, with origin/integration merged at `d6760b8`. It fixes the
web, API, MCP, OpenAPI, docs and people-experience findings of review round 1; the engine's
branch fixes the rest. Each fix is its own commit.

| Finding | Commit | What changed |
| --- | --- | --- |
| UX-3 (and UX-15) | `c0e398f` | The live run's stream ends with `done` only once the run is recorded or abandoned, with the verification's address; new steps appear; the recorded page replaces the live one in place |
| SEO-6 | `b2f8764` | Every record value in a copied command is shell-quoted (`crate::shell`); Check.lean is written by a quoted here-document with the name spelled as Lean reads it |
| AGT-6, COR-09, AGT-7, AGT-8, AGT-11 | `9b23df1` | Answers are types (`responses.rs`); the OpenAPI schemas and MCP's input and output schemas are generated from them; MCP refuses arguments that do not fit; new MCP reads; pairs refused with `not_supported` |
| SEO-4 (copy) | `7974084` | No text claims six kernels for every run; About and Submit say which kernels count per Lean version |
| SEO-5 | `62a91d6` | No page or markdown copy offers a pair sent as text |
| AGT-10, SEO-16 | `2fef8b3` | /api, /api.md, /mcp and /mcp.md list routes and tools from the code; docs/api.md and docs/mcp.md corrected; `server-json` needs no secret |
| UX-7 | `7c55540` | The submission page lists what a run checked and did not list, with the reason |
| UX-8, SEO-12 | `61ed833` | A run's page offers spec.json and environment.json; /witness gives the registration form; `unknown_witness` names it |
| UX-5 | `87941d2` | Breadcrumbs and headings wrap long names: 1,635 px of sideways scroll at 390 px before, 0 after |
| AGT-12 | `32aeafe` | The skill matches the tools and fields served |
| AGT-14 (Low) | `2d39861` | REST finds a project slug in any letter case |
| AGT-8 | `487f2a4` | docs/web-status.md lists the new reads; issue #32 tracks a build read and MCP status |

### Checks

Postgres 16 on 127.0.0.1:55571; qed-web from this branch on 127.0.0.1:8577 seeded with `qed-seed
--reset` (402 theorems, 16 verifications, 16 log entries, all fixtures). Builds with
`CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo clippy --all-targets --locked -- -D warnings` | clean (the whole workspace) |
| `cargo test --locked --no-fail-fast -p qed-web` against Postgres 16 | 39 pass: 28 unit, and check_commands 1, live_run 1, openapi 2, project_names 1, review 1, site 1, submission_page 1, trust 1, visibility 1, witness 1 |
| `tests/live_run.rs` | a run paused between steps and between sealing and recording stays `steps`; `done` with the verification's address only after recording |
| `tests/check_commands.rs` | the copied commands run in `sh` with stand-ins for git, lake and curl, for names with `'`, `$()`, backticks, a line break and «», a hostile repository and module: each tool gets the record's value, Check.lean holds exactly three lines, nothing else runs |
| `tests/openapi.rs` | 41 REST calls (errors included) fit their generated schemas strictly; all 17 MCP tools fit their output schemas; 10 bad MCP arguments are refused with the field, the rule and the value; every route and tool is in docs/api.md, docs/mcp.md, /api, /api.md, /mcp, /mcp.md and the skill; the 13 curl examples of docs/api.md run with jq and print the documented fields. With the old docs it fails with `Cannot iterate over number (6)` |
| `python3 -I crates/qed-web/tests/e2e/check_site.py http://127.0.0.1:8577 <out> axe.min.js --quick` (Chrome, axe-core 4.10.3) | 0 problems in 30 page types × 390 and 1280 px × light and dark: no sideways scroll (also with a 190-character name in the breadcrumb and headings at 390 px), targets at least 24 px, focus visible, one h1, axe WCAG 2.2 A and AA 0 violations |
| a live run in Chrome at 390 px, moved by SQL | between steps and after sealing it keeps following; a new step appears; on recording the verification's page replaces it, the address changes, focus stays on the step's summary, the live region says "The run has finished: …"; axe 0 before and after |
| `QED_BASE_URL=https://qedsquare.com qed-web server-json` without `QED_SECRET` | prints the record |
| MCP over HTTP (`tools/list`, a bad `limit`, `get_log_entries`, `submit_pair`) | 17 tools; `bad_request` naming `limit`; two entries with `prev` and `entry_sha256`; `not_supported` |
| grep of every added line and commit message for the words AGENTS.md "Writing" bans | none |

## Round 1 fixes (soundness and data)

Branch `integration`, from `60bb558`; `fix-experience` is merged in `23fee70`. These commits fix
the soundness, engine and data findings of review round 1 and the people findings UX-1, UX-2,
UX-4, UX-6, UX-9 and UX-11. Each fix is its own commit, its test written first; where a test was
added after the code, it was shown to fail with the fix taken out (the "mutation" column).

| Finding | Commit | What changed | Shown by |
| --- | --- | --- | --- |
| SEC-01 (Critical) | `d6760b8` | Module kernels replay every module the run wrote, the project's and every fetched package's; a module QED cannot name, a link or a special file faults the run | `n10_dependency_adds_false` and `n11_module_name_left_out` passed on v4.33.1 before (`1 = 2` listed as verified) and end in a fail and a fault after, on both toolchains |
| COR-04 | `5c140ef` | The migrator ignores applied versions it does not know, so a rolled-back release starts | a test inserts version 99999 and migrates; mutation fails it |
| COR-06, COR-05 (queue) | `ed361f8` | A failed job abandons its run and requeues or faults its candidate; a released lease does the same; `enqueue_new` says whether the job is new | jobs tests; mutation fails them |
| COR-01, AGT-2/UX-4, COR-12 | `579af8c` | A failed QED re-check of the same subject in the same environment takes the listing back; the search vector is the site's (`simple`; name, title, docstring, statement); record() tests with a project | mutations M2, M3, COR-01 and the stemmed vector each fail a test |
| SEO-3/AGT-1/UX-1, COR-11/SEC-05, UX-9, SEC-03 (docstrings), SEO-2/COR-08/UX-2 | `e4cfeae` | QED prints statements from the export with core notation and the declaration's binders; the export step writes the describe lines (no pretty printer, no extensions); names from parts, `«»` names listed; a pair shows the challenge's statement, or the solution's negation for a disproof | `tests/statements.rs`: 27 theorems read as Lean prints them, on both toolchains; export bytes equal the old exporter's |
| COR-02/AGT-3, COR-05, COR-06, COR-10 | `9a096cc` | Environments by toolchain; skipped toolchains named; errors abandon the run; sweeps scheduled | worker tests |
| COR-03, COR-02/AGT-3 (site), AGT-5/UX-6 | `de9b1da` | No fake checker outside tests (503 `not_available`); `lean-toolchain` read at submission; queue position | qed-web tests `checker`, `submissions` |
| SEO-1 (Critical), COR-07/AGT-9/SEO-4 (data) | `95d0c66` | A disproof says so on every surface (`polarity`); counts count counted kernels only, advisory ones apart | qed-web `disproof` test over page, API, MCP, badge, feed, preview; `advisory_kernels_are_not_counted` |
| AGT-4/UX-11 | `7ff0aca` | Signature in base64; one PEM per key; the /log commands work as written | `tests/log_check.rs` runs the commands verbatim with curl, jq and openssl |
| COR-13 | `10e628c` | A DOI resolves to its own statement after the theorem changed | `tests/trust.rs` |
| SEC-02 | `81c02e6` | Local fetch steps get their own network namespace through slirp4netns, without the host's loopback; dev Postgres on a Unix socket only | `a_fetch_step_never_reaches_the_hosts_loopback` |
| SEC-03 | `1757249` | Describe lines bounded as they parse; `restrict` streams | peak memory below; `a_restricted_export_is_written_from_the_file` |
| SEC-05 (second line) | `64516b4` | A project lists only declarations of the modules it built | unit test fails without the check |
| SEC-06 (Low) | `2fb814a` | No pre-signed URL in a failed collect's reason | tests fail without the fix |
| COR-14, COR-17 (part), docs | this commit | docs/verification.md and docs/architecture.md say what the code does | |
| CI | `bb316b1` | Tests build with line tables only, so the runner keeps disk | CI |

### Peak memory of the describe file (SEC-03)

The process's VmHWM around `read_described`, without the 64 MiB file cap, on files built like
attack D:

| File | Before | After |
| --- | --- | --- |
| 120 docstrings of 1 MB (114 MiB) | 122 MiB | 10 MiB |
| 31 lines of 500,000 binders (236 MiB) | 67 MiB | 20 MiB |
| 32 lines of 4,000 binders with 1,900-character names (233 MiB) | 258 MiB | 57 MiB |
| one line of 4 million name parts (7 MiB) | 115 MiB more | refused at part 257, no new peak |

With the cap, a describe file over 64 MiB faults the run.

### Checks

Rust 1.100.1; Postgres 16 on 127.0.0.1:55517; Lean environments from `deploy/lean/` with the
round 1 `qed-export` (v4.33.1 module replay, v4.36.0 six kernels). Builds with
`CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only`.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo clippy --all-targets --locked -- -D warnings` | clean (the whole workspace) |
| `cargo test --locked --workspace --no-fail-fast` against Postgres 16, at `2fb814a` | 364 pass, 0 fail, in 42 binaries: qed-core 80, qed-doi 45, qed-review 41, qed-verify 33 (and `attacks` and `statements`, which skip without `QED_TEST_ENV`), qed-web 33 and 14 test binaries, qed-worker 31 and `project_names` 4. Each qed-web test binary also runs `fake_pisa`'s two tests |
| the attack corpus, `QED_TEST_ENV` = v4.33.1 core, at `1757249` | 53 of 53 in 230 s |
| the attack corpus, `QED_TEST_ENV` = v4.36.0 core, at `1757249` | 53 of 53 in 396 s |
| the corpus at `d6760b8` (SEC-01) and at `e4cfeae` (new exporter) | 53 of 53 on both toolchains each time |
| `n10`, `n11` and `tests/statements.rs` at `64516b4`, both toolchains | pass |
| `a_fetch_step_never_reaches_the_hosts_loopback` (bubblewrap 0.9.0, slirp4netns 1.2.1) | a fetch step has its own `tap0`; 127.0.0.1 and 10.0.2.2 of a listener on the host's loopback are refused; with `HTTPS_PROXY` on the host's loopback it is rewritten to 10.0.2.2 and reached, and the log says so |
| `scripts/dev-db.sh` | `listen_addresses` is empty; a TCP connection is refused |
| `python3 -I crates/qed-web/tests/e2e/check_site.py http://127.0.0.1:55531 <out> axe.min.js --quick` (Chrome, axe-core 4.10.3, `qed-seed --reset`: 402 theorems, 16 verifications) at `2fb814a` | 0 problems in 30 page types × 390 and 1280 px × light and dark |
| CI on the pushed heads | `81c02e6` and `2fb814a`: success (runs 46991858962, 46995446889); earlier heads were cancelled by newer pushes; later heads in PR #30's `## Status` |

## Round 2 fixes (soundness)

Branch `fix-r2-soundness`, from `bcc6ea0`. It fixes the soundness, printer and data findings of
review round 2 (`round2-security.md`, `round2-correctness.md`, and UX2-6, UX2-7, SEO2-6, AGT2-3,
UX2-8). Each fix is its own commit, its test written first or shown to fail without the fix.

Twice a submission got `False` and `1 = 2` listed as verified on v4.33.1, because the counted kernels
trusted compiled files the submission controlled: SEC-01 in round 1, SEC2-01 (a module split into
parts, of which the kernels checked the last and importers loaded the first) and SEC2-02 (a run
module under a root of the environment) in round 2. The class is closed as one design, recorded in
[ADR 0005](decisions/0005-modules-qed-built.md) and docs/verification.md, "What a run may bring":
nothing compiled comes in, fetched packages are built from source, the environment comes first on
`LEAN_PATH` and its roots are the environment's alone, and a module in parts faults where module
kernels count.

| Finding | Commit | What changed | Shown by |
| --- | --- | --- | --- |
| SEC2-01, SEC2-02 (Critical), the corpus | `0f259c6` | Attacks `n12`–`n15`: split parts and a shadowed root, committed and written during the build | all four pass at `bcc6ea0` on v4.33.1 (table below) |
| SEC2-01, SEC2-02, SEC-01 class | `c81ad95` | `libraries.rs`: refuse compiled files, `.lake` and native libraries before the build and after the fetch; no Mathlib cache; environment first on `LEAN_PATH`; a run module under an environment root, or a root two run libraries share, faults; a module in parts faults under module kernels; an environment package at another revision is refused before the fetch | unit tests in `libraries.rs`, `env.rs`, `pipeline.rs`; `n10`–`n15` on both toolchains |
| COR2-01 (High), SEC2-04, UX2-6, COR2-03, COR2-08 | `54ab6bc` | The printer: an arrow is `infixr:25`, never a trailing binder; `fun` may end an application; `@` and every argument where a hidden instance mentions a constant the run declared, unless the operation is on a type the run declared or the class is `Decidable`; if-then-else, dependent if, tuples, list literals, coercions with their target, over-applied binary notation, `nat_lit`; a `def … : Prop` target by its value; a disproof's own module and line | `tests/statements.rs`: 50 statements match Lean's `#check` (with the stated departures) and Lean reads each back as the same term, on both toolchains; mutations M7 and M8 fail it; `a_prop_definition_is_shown_by_its_value`, `a_disproof_names_the_solutions_module` |
| UX2-7 | `c5d3047` | An axiom is never auxiliary, so `native_decide`'s axiom gets a row; the page shows each extra axiom's statement and, for `native_decide`'s two forms and `Lean.trustCompiler`, what it means; About names the 4.36 form | `axiom_meaning` and `is_auxiliary` unit tests |
| SEC2-03 (Medium) | `b12985e` | The DOI fallback takes only the theorem's own project's runs, and no declaration that rests on `sorryAx` | `tests/trust.rs` with a decoy in another project and a sorry decoy; fails without the fix |
| SEO2-6, AGT2-3, COR2-05, UX2-8 (Medium) | `8fdaeb3` | A declaration's verdicts overlay only its own run; `last_verified_at` is documented as the last pass, the skill points at `verification.finished_at` | `tests/taken_back.rs`; fails without the fix (Lean paranoid "accepted") |
| COR2-02 (High) | `7db21a2` | A theorem moves only to a run of the candidate it rests on or a newer one | `a_recheck_of_an_older_commit_never_moves_the_theorem_back`; fails without the fix |
| COR2-06 (Medium) | `9ab984a` | A run in another environment than the candidate's last pass changes neither listing nor candidate; the sample takes candidates a listed theorem rests on | `a_run_in_another_environment_leaves_the_candidate_alone`; fails without the fix |
| COR2-04 (Medium) | `94bbeda` | The lease release takes the job's new state from `released` | the lease path of `a_failed_job_leaves_a_recorded_state`; fails without the fix (`queued`) |
| SEC2-06 (Low), COR2-11 (Low) | `689959b` | `dev-db.sh` puts its socket in `/tmp/qed-dev-db-<uid>`; the worker test accepts a URL with a query | `dev-db.sh` run: socket answers, TCP refused; `shellcheck` clean |
| COR2-09 (Low), docs | `7f86695` and this commit | docs/verification.md says how a run chooses its environment; ADR 0005; the rest of the round's design | |

SEC2-05, COR2-09's code, and the rest of COR2-10 are in the follow-up list (`lows.md`).

### The attacks, before and after

`QED_TEST_ENV` = the round 1 test environments (`envs-r1`), `ELAN_HOME=/home/claude/lean/elan`,
bubblewrap. "Before" ran the new attack tests and fixtures on a scratch checkout of `bcc6ea0`.

| Attack | v4.33.1 at `bcc6ea0` | v4.33.1 after | v4.36.0 at `bcc6ea0` | v4.36.0 after |
| --- | --- | --- | --- | --- |
| `n12_split_module_parts` (SEC2-01, parts committed) | **pass**: `Fake.bad : False`, `Proj.one_eq_two : 1 = 2` listed | fault: `.lake` is a Lake build directory | fail: `kernel:lean-default` | fault, same reason |
| `n13_shadows_environment_root` (SEC2-02, committed) | **pass**: `P.bad : False`, `P.one_eq_two : 1 = 2` | fault: `.lake` | fail: `kernel:lean-default` | fault, same reason |
| `n14_parts_written_during_build` (SEC2-01 by `#eval`) | **pass**: `Fake.bad`, `P.one_eq_two : 1 = 2` | fault: a module in parts, `Fake.olean.server` | fail: `kernel:lean-default` | fail: `kernel:lean-default` (parts are read by Lean's import there) |
| `n15_root_written_during_build` (SEC2-02 by `#eval`) | **pass**: `P.bad`, `P.one_eq_two : 1 = 2` | fault: module `Base` under a root the environment provides | fail: `kernel:lean-default` | fault, same reason |
| `n10_dependency_adds_false` | fail | fail | fail | fail |
| `n11_module_name_left_out` | fault | fault | fault | fault |

Variants tried against the design, beyond `n14` and `n15` (a compiled file written during the build
under a name QED accepts):

- **`moreLeanArgs = ["-Ddebug.skipKernelTC=true"]`** with a module whose `#eval` adds
  `K.bad : False` through `addDecl`, which skips the kernel under that option, and
  `K.one_eq_two : 1 = 2` from it (`qed-verify run` on v4.33.1): fail,
  `kernel:lean-4.33.1: … while replaying declaration 'K.bad'`. The option reaches the build only;
  the counted kernels replay every run module.
- **`moreLeanArgs = ["--load-dynlib=libplug.so"]`** with the library committed (`qed-verify run` on
  v4.33.1): fault at `fetch:source`, "libplug.so is a native library or object". A plugin or
  `precompileModules` library made during the build runs code in the build only, as `#eval` can;
  the kernels and the exporter are separate steps with QED's own command line and environment
  (`--clearenv`).
- **An environment variable set from the lakefile.** It reaches Lake and `lean` in the build step
  only, for the same reason.
- **A single-part module written during the build with an unchecked `False`.** It is a run module,
  so both counted kernels replay it (`n10`'s technique, without a package).
- **A module whose names and constants disagree** (an importer maps `X.bad` to another
  declaration). The export names the declaration by its own name, and the export parser refuses a
  reference to a constant the export does not declare (`an_undeclared_reference_is_refused`), so it
  never reaches a listing. This was wrong: round 3 listed `False` this way (SEC3-01, SEC3-02; see
  [Round 3 fixes (soundness and data)](#round-3-fixes-soundness-and-data)).

None beat the design, so none was added beyond `n12`–`n15`; `n14` and `n15` are the first variant,
a compiled file written during the build under a name QED accepts.

### Whole-closure replay on v4.33.1, evaluated

Neither counted kernel reads an export on v4.33.1 (no `--from-export` in its `leanchecker`, no
export reader in lean4lean `61ff34d`), and the v4.36 export kernels are no sound judge of v4.33.1
exports. Both have `--fresh`, which replays every constant Lean's import loads into an empty
environment and would remove the trust in module files.

| Command (module importing only `Init`, 2 shared vCPU) | Wall | CPU |
| --- | --- | --- |
| `leanchecker --fresh A` (v4.33.1) | 1 min 55 s | 65 s |
| `lean4lean --fresh A` (`61ff34d`) | 2 min 1 s | 94 s, 63,937 declarations |

The cost grows with the whole import closure in every run: `Lean` for a project that imports it,
Mathlib for the catalogue's environment. ADR 0005 keeps module replay with the rules above for now.

### Checks

Rust 1.100.1; Postgres 16 on a Unix socket under `/tmp/fixr2/pg` (port 55617); builds with
`CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` and the shared target.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | clean |
| `cargo test --workspace --locked --no-fail-fast` against Postgres 16 | 383 pass, 0 fail, in 43 binaries: qed-core 83, qed-doi 45, qed-review 41, qed-verify 100, qed-web 79, qed-worker 35 (`attacks` and `statements` skip without `QED_TEST_ENV`) |
| the new tests with each fix taken out | `a_recheck_of_an_older_commit…`, `a_run_in_another_environment…`, `a_failed_job_leaves_a_recorded_state`, `dois_resolve_and_reviews_stay_opinions`, `a_taken_back_theorem…` each fail with the reviewer's symptom |
| `QED_TEST_ENV=…/envs-r1/env-test-v4.33.1-core.json cargo test -p qed-verify --test attacks --test statements -- --test-threads=1`, at `689959b` | attacks 59 of 59 (the 53 of round 1, `n12`–`n15`, `a_prop_definition_is_shown_by_its_value`, `a_disproof_names_the_solutions_module`) in 200 s; statements 1 of 1, 50 statements read back as the same term |
| the same with `env-test-v4.36.0-core.json` | attacks 59 of 59 in 224 s; statements 1 of 1 |
| `qed-verify run --env env-test-v4.36.0-core.json` on a project with `instance (priority := high) N.two : OfNat Nat 2 := ⟨1⟩` and `theorem N.one_eq_two : (1 : Nat) = 2 := rfl` (SEC2-04, the reviewer's case) | pass; listed `N.one_eq_two : 1 = @OfNat.ofNat Nat (nat_lit 2) N.two`, statement hash `083f2a2073c8dad9…`. At `bcc6ea0` the same run listed `1 = 2` with the same hash |
| `tests/statements.rs` with M7 (arrow's left operand at 25) or M8 (`^` left-associative) | fails: `((p → q) → r)` printed `p → q → r`; `(a ^ b) ^ c` printed `a ^ b ^ c` |
| pipeline tests (`python-ci -m unittest discover -s scripts/tests`) | 88 pass |
| `shellcheck scripts/dev-db.sh scripts/dev.sh`; `PG_PORT=55618 scripts/dev-db.sh` | clean; the socket in `/tmp/qed-dev-db-0` answers, TCP to 127.0.0.1:55618 is refused |

## Round 2 fixes (experience)

Branch `fix-r2-experience`, from `bcc6ea0`, with `origin/fix-r2-soundness` merged. It fixes the web,
API, MCP, docs and people-experience findings of review round 2; the soundness branch fixes the
rest (SEC2, the delisted record, the statement printer). Each fix is its own commit, test first.

| Finding | Commit | What changed |
| --- | --- | --- |
| UX2-1 (fixtures) | `53f678e` | `qed-seed` stores statements as the engine prints them (`∀ (n : Nat), …`), so tests and `check_site.py` meet production's text |
| AGT2-1, SEO2-2, UX2-1, AGT2-6, AGT2-9, COR2-12 | `d2b9ad8` | `statement_shapes` (migration 0106) holds the MD5 of each listed declaration's shape, filled by qed-web from a trigger's queue; "Already proved?" looks the input's shape up by index. The shape reads attributes, modifiers, `«»` names, `∀` and binders before the colon, `ℕ` and `Nat`, `∃ n : T` and `∃ n`, `∉`, brackets and chained dot notation. `disproved` lists theorems that state the negation; a hash-only miss says it looked up a hash |
| AGT2-2, SEO2-1, SEO2-3, SEO2-4 | `08da384` | The badge image and the rail say "Disproof verified"; items and records carry `summary` ("QED verified a disproof of X on …"); the project markdown and MCP resources use it; polarity is explained in the skill (with a disproof report), the MCP instructions and tool descriptions, docs/api.md and docs/mcp.md |
| AGT2-4 | `3a1ce60` | Without a Lean checker, MCP does not list `check_lean`, search answers leave `similar_in_meaning` out, and `/api.md`, `/llms.txt`, `/mcp`, the search page and `/status` say so |
| AGT2-5 | `af5c9fb` | Submissions name the run under way (`running`); `get_verification` and `get_step_log` read it with `result: running`, `sealed: false` |
| SEO2-5 | `e91f163` | The pair refusal and the submit page say that a repository is checked as a project, with no challenge compared |
| UX2-2, SEO2-7, COR2-07, AGT2-8 | `4c817ad` | A Lean 4.33.1 run keeps seven kernel verdicts: Lean 4.36's kernel follows the six as "Lean default 4.36"; 5 advisory kernels are counted, not 4 |
| UX2-3, SEO2-8 | `4359557` | Advisory marks are short and at full colour; the legend, About and AGENTS.md Brand explain them; `tests/contrast.rs` checks 3:1 in both themes |
| UX2-4 | `84678a8` | A pair's repository, commit and proof file come from its attestation (origin and inputs) or its candidate spec; the rail, citation, commands and "Proof source" use them; the seed lists pairs with their kind and polarity |
| UX2-5 | `899fecf` | `environment.json` lists each kernel as the attestation records it: command, version, binary hash |

Contrast of the advisory marks against the page (WCAG formula, colours from `site.css`), before at
opacity 0.4 and after at full colour:

| Mark colour | Light before | Light after | Dark before | Dark after |
| --- | --- | --- | --- | --- |
| `--ink` (accepted) | 2.50 | 15.97 | 3.35 | 15.32 |
| `--ink-3` (declined, not run) | 1.77 | 5.41 | 2.08 | 6.78 |
| `--bad` (rejected) | 2.00 | 6.10 | 2.42 | 9.12 |
| `--warn` (no verdict) | 1.81 | 5.52 | 2.51 | 9.74 |

The site has no rule of its own for `prefers-contrast: more`, so the "more contrast" mode draws the
same colours; Chrome confirmed the computed styles below.

### Checks

Postgres 16 on its Unix socket (port 55671); qed-web from this branch at `fed0bad` (the merge with
`origin/fix-r2-soundness` at `c5d3047`) on 127.0.0.1:8471, seeded with `qed-seed --reset` (402
theorems, 16 verifications, 16 log entries, all fixtures). Builds with `CARGO_INCREMENTAL=0
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` in the shared target.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo clippy --all-targets --locked -- -D warnings` | clean (the whole workspace, after the merge) |
| `cargo test --locked --no-fail-fast -p qed-web -p qed-core` against Postgres 16, after the merge | 176 pass, 0 fail: qed-core 84, qed-web 34 unit and 19 test binaries (each also runs `fake_pisa`'s two tests) |
| `tests/find_statement.rs` | 19 inputs the reviewers sent (the theorem's own source line, binders before the colon, `ℕ` and `Nat`, `∃ n : Nat`, `p ∨ ¬p`, `l.reverse.reverse`) find the engine-printed statement over MCP and REST with "Probably"; four spellings of `List.reverse l = l` list the verified disproof in `disproved` ("Probably disproved"), never in `similar`; a hash miss says "QED lists no verified theorem with this hash"; a theorem listed after the site started is found by its shape at once |
| `qed-core` unit tests `statement::tests` | 29 input and stored pairs share a shape; 5 different statements keep different shapes; a whole negation gives the statement it negates, and `¬a ∧ b`, `∀ x, ¬…` do not |
| `tests/disproof.rs` | the badge alt, the rail, `summary`, the project `.md`, `resources/list`, three tool descriptions, the MCP instructions, the skill, docs/api.md and docs/mcp.md say "disproof"; a conditional summary names its axioms; a v4.33.1 run shows 7 kernel verdicts and "5 advisory kernels also ran" |
| `tests/checker.rs` | with and without a checker: `tools/list`, `/mcp`, `/mcp.md`, `/api.md`, `/llms.txt`, the search page, REST and MCP search offer `check_lean` and meaning search exactly when one is configured; `/status` says "not configured" |
| `tests/running_run.rs` | `get_submission` names the running run; REST and MCP read it with `result: running`, `sealed: false`, two steps (passed, running) and the running step's log |
| `tests/submissions.rs` | the pair refusal (REST), the submit page, MCP `tools/list`, the skill and docs/api.md never say "push both files"; the page says "No challenge is compared." |
| `tests/contrast.rs` | `--ink`, `--ink-3`, `--bad`, `--warn` on `--paper` are 3:1 or more in both themes, and no rule fades a mark. On the old `site.css` it fails: `.k.adv fades a kernel mark: opacity: .4` |
| `tests/pair_provenance.rs` | a pair attested as the engine attests one, and a seeded pair with the engine's spec: Commit row, no placeholder, `git checkout <commit>`, `lake env lean <proof file>`, "Proof source" names the proof file, API `commit` and `pair_files` |
| `tests/run_environment.rs` | after the `environments` row changes, `environment.json` still gives the attested kernel command, version and binary hash, and keeps advisory and comparator steps |
| `python3 -I crates/qed-web/tests/e2e/check_site.py http://127.0.0.1:8471 <out> axe.min.js --quick` (Chrome, axe-core 4.10.3) | exit 0: "0 problems in 32 page types x 2 widths x 2 themes", the two new types being a disproof's page and the statement it refutes. No sideways scroll, targets at least 24 px, focus visible, one h1, axe WCAG 2.2 A and AA 0 violations |
| Playwright on a theorem page whose run has 5 advisory kernels, 390 and 1280 px, light and dark, `prefers-contrast` no-preference and more | 10 advisory marks, heights 12 px and 7 px, opacity 1; lowest contrast against the page 5.41:1 light and 6.78:1 dark in both contrast modes; axe 0 violations on all 8 |
| `curl /api/v1/statements/find` on the running site | `theorem t (m n : Nat) : m + n = n + m`, `(m n : ℕ) : m + n = n + m`, `theorem t : 2 ^ 10 = 1024` and `l.reverse.reverse = l` answer "Probably" with the fixture theorem; `statement_shapes` holds 403 rows, 0 pending, 400 shapes, 8 negations |
| MCP `tools/list` on the running site (no `QED_PISA_URL`) | 16 tools, no `check_lean` |
| grep of every added line for the words AGENTS.md "Writing" bans, em dashes and exclamation marks | none |

## Combined head

`fix-r2-experience` at `b3c585d` merges `origin/fix-r2-soundness` at `dc108f9` (code final at
`689959b`). The two branches conflicted only in this file, which keeps both round 2 sections, and
in the skill, which keeps the polarity and `summary` lines and the soundness branch's date line.
Postgres 16 on a Unix socket under `/tmp/fixr2w/pg` (port 55671); builds with
`CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` in the shared target.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | clean |
| `cargo test --workspace --locked --no-fail-fast` against Postgres 16 | 402 pass, 0 fail, in 48 binaries: qed-core 86, qed-doi 45, qed-review 41, qed-verify 100 (`attacks` 59 and `statements` 1 skip their Lean runs without `QED_TEST_ENV`), qed-web 95, qed-worker 35 |
| `TOOLS_DIR=/tmp/fixr2w/tools scripts/install-ci-tools.sh python`; `python-ci -m unittest discover -s scripts/tests -t scripts/tests` | 88 pass |
| `qed-seed --reset`; qed-web on 127.0.0.1:8471; `python3 -I crates/qed-web/tests/e2e/check_site.py http://127.0.0.1:8471 <out> axe.min.js --quick` (Chrome, axe-core 4.10.3) | exit 0: "0 problems in 32 page types x 2 widths x 2 themes", axe WCAG 2.2 A and AA 0 violations |
| `statement_shapes` on the seeded site | 403 rows, 0 pending, 400 shapes, 8 negations |
| MCP `tools/list` on the seeded site (no `QED_PISA_URL`) | 16 tools, no `check_lean` |

## Round 3 fixes (soundness and data)

Branch `fix-r3-soundness`, from `b1165bc`. It fixes the soundness and data findings of review
round 3: SEC3-01, SEC3-02 and SEC3-04 (`round3-security.md`), COR3-01 to COR3-04
(`round3-correctness.md`), the printer part of UX3-1, UX3-3 and UX3-4 (`round3-people.md`), AGT3-2
and AGT3-4 (`round3-agents.md`), and SEO3-2 and SEO3-9 (`round3-seo-copy.md`). Each fix is its own
commit, its test written first or shown to fail without the fix.

A submission got `False` and `1 = 2` listed as verified on v4.33.1 twice more, through the table
inside one module: v4.33.1's `leanchecker` and lean4lean check each constant under its own name and
keep the last entry of a name, while Lean's import binds `constNames[i]` to `constants[i]` and keeps
the first. ADR 0005 said each module was read "the way every import reads it"; that was wrong. Its
decisions 5 and 6 close the class: `qed-modcheck` refuses a module whose names and constants
disagree, before the export, and the core v4.33.1 environment replays the whole import closure
(`fresh`), so its kernels check what importers load.

| Finding | Commit | What changed | Shown by |
| --- | --- | --- | --- |
| SEC3-01, SEC3-02 (Critical), the corpus | `12c6e8c` | Attacks `n18_constants_swapped` and `n19_name_twice`, rebuilt from the review's "swap" and "dup" | both pass at `12c6e8c` on v4.33.1 (table below) |
| SEC3-01, SEC3-02 | `0a7ac93`, `8f772f0` | `qed-modcheck` (`deploy/lean/qed-export/QedModcheck.lean`), built with `qed-export` per toolchain and shipped in the verify image: the counted step `check:modules` after the build, before the export, wherever counted kernels read modules; a second line in `qed-export`; kernel input `fresh` with a root module `QedRoot` that no run module may take | `n18`, `n19` on both toolchains and both v4.33.1 profiles; `a14_garbage_module` faults at `check:modules` |
| COR3-01, UX3-4 (High) | `e4ad067` | A run elsewhere leaves the candidate's state when the sweep queues it (`enqueue_verify`), when the worker starts it (`registry::begin_run`) and when it is recorded, and leaves the listing; the sample takes candidates a listing rests on, in the listing's environment (`sample_candidates`) | `a_run_in_another_environment_leaves_the_candidate_alone`, through `begin_run` and `sample_candidates`; fails with the listing gate removed |
| COR3-03 (High) | `e49fedf` | `fetch:source` lists the commit's ancestors (`git rev-list --max-count=200000`); a theorem moves from commit A to B only when A is one of them; candidate creation time decides only for pairs | `a_run_of_an_older_commit_never_moves_the_theorem_back` (an older commit submitted later, then a descendant); fails with the round 2 rule ("still c2's run"); `n10` checks the ancestry a run reports |
| COR3-02 (High) | `f59e898` | A constant whose name, or first part, is a variable in scope is printed `_root_.name`, also as a coercion's target | `Stmt.capture`, `Stmt.capture_part` |
| COR3-04 (Medium), UX3-1 (printer) | `1dc19e3` | A numeral that is not a `Nat` is printed `(1 : Fin 1)`; every `∃` variable shows its type, grouped as `∀` groups them; the statement shape still matches the new form; the seed's texts follow | `tests/statements.rs`: 57 statements match the expectations and read back as the same term on both toolchains; the round 2 printer fails 11 of them |
| AGT3-2 (Medium) | `b1c996c` | A submission whose run faulted is `finished: false` while QED will try again, with `poll_after_seconds` set to the next attempt; the page says when; the skill and docs/api.md say so | `a_fault_qed_tries_again_is_not_finished`; fails before the fix (`finished: true`, `queue_position: 3`) |
| UX3-3 (Medium) | `c0008a2` | The `native_decide` explanation needs the compiler's shape: `Decidable.decide p = Bool.true`, a parent `T` that uses the axiom, and a line inside `T` (Lean 4.36's export of a real use: theorem line 4, axiom line 5); any other declared axiom reads "The run's source declares this axiom." | `axiom_meaning` unit tests (the review's case and two more forgeries, each accepted by Lean 4.36); `only_the_compilers_axiom_reads_as_native_decide` on the page |
| AGT3-4 (Low) | `cad7523` | A step the trusted side changes after it finished (a compiled file found after `fetch:source`) is sent again before the seal, so `get_verification` names the failed step | every corpus run checks that the live record of each step ends as the attestation says; `n12` fails without the fix |
| SEO3-2, SEO3-9, SEC3-04 | `1993d26` | About, the submit page, the skill, docs/architecture.md, docs/operations.md and deploy/README.md: no Mathlib cache, what the v4.33.1 kernels read, what QED trusts, and what a repository must not hold | |
| docs | `3582b51`, `3363190` | Run order by ancestry and runs elsewhere; ADR 0005 decisions 5 and 6, and docs/verification.md, "The names and constants of a module" and "Whole-closure replay (`fresh`)" | |

The other Lows of these lenses are in `lows.md`, "From round 3".

### The attacks, before and after

"Before" is `12c6e8c`, the new attacks on the round 2 pipeline, with the round 1 environment files
(`envs-r1`). "After" is the final head with `envs-r3`.

| Attack | v4.33.1 before | v4.33.1 after, `fresh` (core) | v4.33.1 after, module replay | v4.36.0 before | v4.36.0 after |
| --- | --- | --- | --- | --- | --- |
| `n18_constants_swapped` (SEC3-01) | **pass**: `P.bad : False`, `P.one_eq_two : 1 = 2`, no axioms | fail: `check:modules`, as in module replay | fail: `check:modules`, "name 0 is Fake.b, and constant 0 is Fake.a" | fail: `kernel:lean-default` | fault: `export:project`, "the names and constants of the module disagree at Fake.b" (`qed-export`) |
| `n19_name_twice` (SEC3-02) | **pass**: `Fake.bad : False`, `P.one_eq_two : 1 = 2`, no axioms | fail: `check:modules`, as in module replay | fail: `check:modules`, "Fake.bad is declared twice" | fail: `kernel:lean-default` | fault: `export:project`, the same at `Fake.bad` |

Variants tried, each built by `n19`'s writer with one change and checked by hand on v4.33.1
(`qed-modcheck Fake P`, `leanchecker` and lean4lean on `Fake` and on `P`, and a file that imports
`P`):

- **The duplicate the other way round** (the axiom first, then the theorem `Fake.bad : False :=
  True.intro`). Lean's import keeps the theorem, which subsumes the axiom. Both kernels take the
  theorem and reject `Fake` (`leanchecker` exit 1). `qed-modcheck`: "Fake.bad is declared twice",
  exit 1.
- **Lists of different length** (one more constant than names). Both kernels reject `Fake`.
  `qed-modcheck`: "2 names but 3 constants", exit 1.

In both, `P` alone passes both kernels, as in `n19`: the pipeline replays every run module, `Fake`
included, and `qed-modcheck` refuses before that. Neither beat the design, so neither was added to
the corpus.

### Whole-closure replay, measured

| Command (2 shared vCPU) | Declarations | Wall | CPU |
| --- | --- | --- | --- |
| `leanchecker --fresh` (v4.33.1), a module that imports only `Init` | 63,937 | 1 min 55 s | 65 s |
| `lean4lean --fresh` (`61ff34d`), the same | 63,937 | 2 min 1 s | 94 s |
| `leanchecker --fresh`, a module that imports `Lean` | 195,376 | 4 min 36 s | 124 s |
| `lean4lean --fresh`, the same | 195,376 | 5 min 24 s | 178 s |

The core v4.33.1 environment (`env-test-v4.33.1-core.json` in `envs-r3`) uses `fresh` for both
counted kernels. The Mathlib environment keeps module replay with `qed-modcheck`: `fresh` would
replay Mathlib in every run, and Mathlib was not downloaded here to measure it.

### Checks

Rust 1.100.1; Postgres 16 on a Unix socket under `/tmp/fixr3/pg` (port 55621); builds with
`CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` in the shared target;
`ELAN_HOME=/home/claude/lean/elan`; bubblewrap. Environment files in
`/home/claude/qed-tools/envs-r3`: `env-test-v4.33.1-core.json` (`fresh`),
`env-test-v4.33.1-replay.json` (module replay with `qed-modcheck`), `env-test-v4.36.0-core.json`,
each naming `qed-export` and `qed-modcheck` built by `deploy/lean/build.sh` at this branch.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo test --workspace` against Postgres 16 | 407 pass, 0 fail, in 48 binaries (`attacks` and `statements` skip their Lean runs without `QED_TEST_ENV`) |
| `QED_TEST_ENV=…/env-test-v4.36.0-core.json cargo test -p qed-verify --test statements`; the same with `env-test-v4.33.1-core.json` | 1 of 1 each: 57 statements read back as the same term |
| the corpus (`attacks`, `--test-threads=1`) with `env-test-v4.36.0-core.json` | 61 of 61 in 5 min 1 s |
| the same with `env-test-v4.33.1-replay.json` | 61 of 61 in 3 min 44 s |
| the same with `env-test-v4.33.1-core.json` (`fresh`) | 61 of 61 in 21 min 14 s; the good pairs pass with both counted kernels on `fresh` |
| the new tests with each fix taken out | `a_run_of_an_older_commit…` ("still c2's run"), `a_run_in_another_environment…`, `a_fault_qed_tries_again_is_not_finished`, `an_axiom_the_source_wrote_is_the_sources`, `statements` (11 expectations), `n12`'s live record each fail |

### Not verified

- The production environment files are not in this repository. Each one whose counted kernels read
  modules must name `module_check` (`/opt/qed-export/<toolchain>/bin/qed-modcheck` in the verify
  image), or every run faults; the core v4.33.1 one must set `input: fresh` for both counted
  kernels, with the arguments `--fresh {root}`.
- `fresh` was measured on 2 shared vCPU here, not on the qed-lean node. A core v4.33.1 run that
  imports `Lean` needs about 5.5 minutes of wall time per counted kernel.
- The verify image with `qed-modcheck` was not built here (hadolint is clean); the tools were built
  with `deploy/lean/build.sh` for both toolchains.

## Round 3 fixes (experience)

`fix-r3-experience`, from `integration` at `b1165bc`, fixes the statement lookup and the site's
words from review round 3 (lenses: people, agents, SEO and copy, and SEC3-03 of security). The
soundness branch fixes the printer and the rest. Each fix is its own commit, test first.

| Finding | Commit | What changed |
| --- | --- | --- |
| SEC3-03 | `7838bfa` | The statement parser measures how deep brackets, `¬` and binders nest before anything recurses and refuses more than 400 levels with a reason (`parsed: false`). It works on slices of one token buffer and strips leading `¬` in a loop. On the debug build, 9,990 nested brackets (REST) answer `parsed: false` in 38 ms and 3,500 `¬` (the site) in 12 ms, and the server goes on serving |
| SEO3-1, AGT3-1, UX3-1, AGT3-5, AGT3-6, SEO3-5, UX3-5, UX3-3 (answer) | `abfcf09` | The shape keeps every binder type (`∀`, `∃`, `fun`) and the brackets of a premise of more than one word, reads a binder's body to the end of its group, and does not split `p ↔ q → r` at the arrow. Migration 0107 stores the shape without binder types, so a type one side leaves out agrees with any type; a type the stored text leaves out never counts for a negation. Only a hash match is exact: text matches are candidates in `similar` (`same_shape`, `similar_statement`) and `negations` (`negated_shape`), on the site, REST, MCP, the skill and both docs. The site words its own answer and shows each candidate's whole statement. The answer names conditional candidates |
| UX3-2 | `d6eb5c9` | The shape reads `#check` forms: a leading `Name :`, field notation on a list, a tuple or a term that starts with a bound variable, `max` and `min`, and `↑x` as a coercion whose target is compared like a binder type |
| UX3-7 | `84ca328` | Brackets that Lean's precedences make redundant are dropped (`p ∨ (¬p)`, `(m * n) % 2`); `/\` and `\/` read as `∧` and `∨`. Lean 4.36 with `pp.parens` confirmed the groupings the tests rely on |
| SEO3-3 | `de5704b` | Uses, Used by and Related statements name a disproof "Disproof of X" and give each item its status and date; a pair's page does not look for related statements in its module, which all solutions share |
| SEO3-4 | `b7cdc30` | The theorem page's JSON-LD has no `alternativeHeadline`: the author's docstring is not given as QED's headline |
| AGT3-3, UX3-6 | `ebb828f` | An unsealed run has no kernel verdicts in the API and no strip on its page; the live page replaces the breadcrumb when it swaps in the recorded run |
| SEO3-7 | `590ce58` | List rows label docstring text "(from the author's docstring)", as the theorem page does |
| SEO3-8 | `f497dc5` | A disproof's namespace is its declaration's; an axiom is not listed again as a definition; no double colon in the disproof's markdown; the DOI miss title has no full stop |
| AGT3-7 | `5169c2a` | docs/mcp.md's error and resource examples were run again; `tests/openapi.rs` now runs the MCP examples as it runs docs/api.md's |

The commit `abfcf09` lacks the scope its subject should have (`fix(web): …`); rewriting it would
need a force push, which was not made.

### Checks

Postgres 16 on a Unix socket under `/tmp/fx3w` (port 55491); builds with `CARGO_INCREMENTAL=0
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` in a target of this branch's own. qed-web at
`5169c2a` on 127.0.0.1:8491, seeded with `qed-seed --reset` (402 theorems, 16 verifications, 240
candidates, 16 log entries, all fixtures).

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | clean |
| `cargo test --workspace --locked --no-fail-fast` against Postgres 16 | 410 pass, 0 fail, in 48 binaries: qed-core 90, qed-doi 45, qed-review 41, qed-verify 100 (`attacks` 59 and `statements` 1 skip their Lean runs without `QED_TEST_ENV`), qed-web 99, qed-worker 35 |
| `qed-core` `statement::tests` | 20,000-character inputs of `¬`, `(`, `[`, `¬(`, `fun`, `∀ x :` and `∃ x,` are refused in under 5 s on a 2 MiB thread, as a tokio worker has; inputs at 400 levels, up to 16,800 characters, still have a shape. The old parser overflows that stack on the same test. 47 input and stored pairs share a shape; 14 pairs from SEO3-1, AGT3-1 and UX3-1 are neither the same nor a negation; 8 pairs agree only where one side leaves a type out; 16 pairs of different statements, 11 of them with brackets that change the grouping, keep different shapes |
| `tests/find_statement.rs` | over MCP and REST: 20 inputs find their theorem as `same_shape`, 5 with a type left out as `similar_statement` with a score, 9 of Lean's `#check` forms and 3 UX3-7 spellings find theirs, and the 10 SEO3-1, AGT3-1 and UX3-1 inputs list their old match neither as `same_shape` nor in `negations`. A disproof is a negation candidate under 4 spellings; `¬ ∀ n : Nat, n + 0 = n` lists the proof (AGT3-6). No answer, page, tool description or schema says "Probably", "same statement", "disproved", "does not hold as written" or "do not try to prove". 9,990 nested brackets and 3,500 `¬` answer `parsed: false` on REST, MCP and the site |
| `tests/disproof.rs`, `tests/trust.rs`, `tests/running_run.rs`, `tests/openapi.rs` | SEO3-3, SEO3-4, SEO3-7, SEO3-8, AGT3-3 and UX3-6 as in the table; each new assertion fails without its fix. The MCP example runner fails when docs/mcp.md shows `exact` where the server sends `similar` |
| headless Chrome on a page with a fake event stream (UX3-6) | after the swap the breadcrumb reads the recorded run's id; with the old `site.js` it kept the live run's |
| `TOOLS_DIR=/tmp/fx3w/tools scripts/install-ci-tools.sh python`; `python-ci -m unittest discover -s scripts/tests -t scripts/tests` | 88 pass |
| `python3 -I crates/qed-web/tests/e2e/check_site.py http://127.0.0.1:8491 <out> axe.min.js --quick` (Chrome, axe-core 4.10.3, npm integrity checked) | exit 0: "0 problems in 32 page types x 2 widths x 2 themes", including "Already proved?" with a negation candidate (`statement-negation`) |
| `statement_shapes` on the seeded site | 403 rows, 0 pending, version 4: 400 shapes, 400 loose shapes, 11 negations |
| `GET /api/v1/statements/find` on the seeded site | `theorem t (m n : Nat) : m + n = n + m`, `theorem t : 2 ^ 10 = 1024` and `QedExamples.reverse_reverse' : ∀ {α : Type} (l : List α), l.reverse.reverse = l` answer "No exact match" with the fixture as `same_shape`, in 7 to 11 ms |
| grep of every added line for the words AGENTS.md "Writing" bans, em dashes, exclamation marks and other registries' names | none |

## What remains

- **The catalogue's Mathlib environment** (`v4.33.1-mathlib-0df444a3`) was built with Mathlib's
  cache. ADR 0005 needs environments built from source; it must be rebuilt before it serves runs.
- **Module replay still reads compiled files with Lean's reader**, which does not validate them.
  The core v4.33.1 environment replays the whole import closure (`fresh`) instead; the Mathlib
  environment keeps module replay with `qed-modcheck` (ADR 0005, decisions 5 and 6).
- **The production environment files** must name `module_check` and, for the core v4.33.1
  environment, set `input: fresh` (Round 3, "Not verified").

- **The Kubernetes executor** is built and tested against a fake cluster and cloud's admission
  policy; no Job has run on a cluster. It needs cloud change 1 and a published verify image. A
  project's build directory is copied back to the worker whole; projects whose dependencies and
  outputs exceed `QED_VERIFY_MAX_OUTPUT_BYTES` fault until their environment provides them. The
  worker's memory was measured with a pair's exports on 7 Dec 2026: 512Mi was OOMKilled, and a
  Formal Conjectures pair's two exports peak at 229 MiB parsed, so runs read exports one at a time
  (`EXPORT_READS`). The describe file is bounded (round 1, SEC-03), the parsed export is not. The `tools` hashes of an
  attestation are read from the worker's own disk, where the toolchains are not; the worker image
  or the environment files need them.
- **The verifier image** is in `NOT_PUBLISHED` (scripts/tests/test_pipeline.py) until it joins the
  pipeline as docs/deployment.md describes.
- **Pair submissions** from the site, the API and MCP are refused until the worker can derive a
  pair's target from two files.
- **The two unmaintained advisories** above.
- **The cargo cache in CI** is restored by `Cargo.lock`'s hash and written only by a push to
  `main`, which has not happened yet, so CI builds from scratch.
- Migration `0001`'s comments name a catalogue; the file cannot change without changing its
  checksum, so the comment stays until the repository goes public.
