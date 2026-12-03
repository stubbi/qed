# Operations

How to run the worker and the verifier. The design is in [verification.md](verification.md). The
Kubernetes manifests live in `stubbi/cloud` (`deploy/apps/qed`); this page lists what they need from
the engine.

## Binaries

| Binary | Where it runs | What it does |
| --- | --- | --- |
| `qed-worker` | Deployment in namespace `qed` | Ingest, the job queue, run orchestration, head signing, Rekor anchoring, sweeps, metrics |
| `qed-verify` | Step pods, and on a witness's own machine | The pipeline steps, the measuring shim, references, witness runs |
| `qed-export` | Step pods (verify image) | Writes NDJSON exports; one build per toolchain |

## Commands

```
qed-worker migrate                       apply migrations
qed-worker serve                         apply migrations, then job loops, housekeeping, DOIs and
                                         reviews when enabled, /healthz and /metrics
qed-worker drain                         run jobs until the queue is empty, then stop
qed-worker keygen                        new log signing key (prints the seed once)
qed-worker sign-head                     sign the head now and anchor it
qed-worker verify-log                    re-check every link, every stored attestation, the latest head
qed-worker ingest-catalogue --repo … --feed … --source-id … --environment … --layout …
qed-worker ingest-releases …             a library's release tags as projects
qed-worker ingest-reservoir --index …    every buildable, OSI-licensed package version
qed-worker submit-project --repo … --commit … --environment …
qed-worker register-witness --key-id … --public-key … --name … [--url …] [--qed-operated]
qed-worker submit-witness-run <file>
qed-worker request-review --project … --name …   queue model reviews of one theorem

qed-verify run --env <env.json> --spec <spec.json> --out <attestation.json> [--blobs <dir>]
qed-verify reference --env <env.json> --out <reference.json>
qed-verify inspect --export <file> <name>…
qed-verify witness keygen --out <key>
qed-verify witness run --env … --spec … --key … --out <signed.json>
```

`qed-verify run` exits 0 on pass, 1 on fail and 3 on fault.

## Configuration of `qed-worker`

| Variable | Default | Meaning |
| --- | --- | --- |
| `DATABASE_URL` | required | Postgres |
| `QED_WORKER_ID` | `worker-<random>` | Lease owner name; unique per replica |
| `QED_ENVIRONMENTS` | `/opt/qed/environments` | Directory of `env-*.json` files (toolchain, packages, kernels, profile, image digests) |
| `QED_DEFAULT_ENVIRONMENT` | none | Environment for candidates that name none |
| `QED_BLOB_DIR` | `/var/lib/qed/blobs` | Local blob store directory |
| `QED_ARTIFACTS_BUCKET`, `QED_ARTIFACTS_REGION` (`nbg1`), `QED_ARTIFACTS_ENDPOINT`, `QED_ARTIFACTS_PREFIX` | none | S3-compatible blob store; used when the bucket is set. Credentials from `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` |
| `QED_LOG_SIGNING_KEY_FILE` | none | The log signing key as a PKCS#8 PEM file, as stubbi/cloud mounts it from the 1Password item `qed-log-signing` |
| `QED_LOG_KEY` | none | The same key as the base64 of its 32-byte seed (`qed-worker keygen`), for local runs. Without either no head is signed |
| `QED_REKOR_URL` | none | `https://rekor.sigstore.dev`, or `memory` for tests; unset means no anchoring |
| `QED_EXECUTOR` | `kube` inside a cluster, else `local` | `local` (bubblewrap) or `kube` |
| `QED_SANDBOX` | `bwrap` | Local sandbox; `none` only for tests on machines without bubblewrap |
| `QED_WORK_ROOT` | `/var/tmp` | Where runs make their work directories. With the Kubernetes executor an absolute path outside `/tmp`, on a volume of its own that holds a run's files and its staged archives |
| `QED_CLASSES` | `S=2,M=1,L=1,XL=0` | Concurrent jobs per cost class |
| `QED_LEASE_SECS` | 120 | Job lease; renewed every third of it |
| `QED_HEAD_INTERVAL_SECS` | 3600 | Head signing interval |
| `QED_HTTP` | none (off) | `/healthz`, for the kubelet, for example `0.0.0.0:8080` |
| `QED_METRICS` | none (off) | `/metrics` and `/healthz`, for example `0.0.0.0:9090` |
| `QED_KEEP_EXPORTS_UP_TO` | 256 MiB | Store exports up to this many bytes in the blob store |
| `QED_SWEEP_CONSTANTS_SIZE` | 20 | Candidates re-run a day so that theorems recorded before migration 3080 get statement constants; 0 turns it off |
| `QED_PISA_URL` | none | PISA client, off when unset; never a verdict source |
| `QED_VERIFY_NAMESPACE`, `QED_VERIFY_IMAGE`, `QED_VERIFY_RUNTIME_CLASS` | `qed-verify`, none, `gvisor-qed` | Kubernetes executor: where Jobs run, the verifier image by digest, the RuntimeClass |
| `QED_VERIFY_POOL`, `QED_VERIFY_PRIORITY_CLASS` | `sciencehub.sh/pool=qed-lean`, `qed` | The node selector and toleration of the QED Lean pool; the Jobs' priority class |
| `QED_VERIFY_VOLUME_SIZE`, `QED_VERIFY_STORAGE_CLASS` | `20Gi`, the cluster's default | Each run's PersistentVolumeClaim |
| `QED_STEP_MEMORY`, `QED_STEP_CPU` | `14Gi`, `1` | A step's memory (requested at the limit) and CPU request |
| `QED_VERIFY_MAX_OUTPUT_BYTES` | 4 GiB | The most a step's outputs may weigh when they are copied back to the worker; fewer than 1,024 chunks of 64 MiB |
| `QED_DOI_ENABLED` and the DataCite settings | off | [dois.md](dois.md) |
| `QED_REVIEWS_ENABLED` and the provider settings | off | [reviews.md](reviews.md) |

## What the Kubernetes manifests need

- **Namespaces.** `qed` for the worker and the site; `qed-verify` for step pods.
- **RBAC.** A Role in `qed-verify` for the worker's service account: `pods` create, get, list, delete;
  `pods/log` get. Nothing else, and no ClusterRole.
- **Step pods.** No service account token, no secrets, public verify image (no pull secret),
  RuntimeClass `gvisor-qed` on the tainted node pool, label `qed.so/step` (`fetch`, `build` or
  `replay`). Requests and limits for CPU, memory and
  `ephemeral-storage` (1 GiB request, 8 GiB limit); every `emptyDir` has a `sizeLimit`.
- **Work volume.** One per run, mounted at `/work` by the orchestrator and the step pods; step pods
  are pinned to the orchestrator's node.
- **NetworkPolicies.** Default deny in `qed-verify`. Pods labelled `qed.so/step: fetch` may reach
  the git hosts and the Mathlib cache by FQDN; `build` and `replay` pods reach nothing.
- **Secrets** (1Password items, as stubbi/cloud names them): the database URL from CloudNativePG
  (`qed-db-app`), `qed-log-signing` (worker only), `qed-object-storage` (the S3 keys of the
  artifacts bucket), `qed-app` (`QED_SECRET`); with DOIs or reviews on, `qed-datacite`,
  `qed-anthropic` and `qed-openai` (worker only).
- **Buckets.** One for blobs (logs, attestations, exports), versioned; one public bucket for the log
  mirror.

## Metrics

| Metric | Type | Labels |
| --- | --- | --- |
| `qed_runs_total` | counter | `result` |
| `qed_run_seconds` | histogram | |
| `qed_step_seconds` | histogram | `kind`, `verdict` |
| `qed_jobs` | gauge | `kind`, `state` |
| `qed_log_head_seq` | gauge | |
| `qed_statement_timeouts_total` (qed-web) | counter | `surface` (`api` for REST and MCP, `page`): statements stopped at the 10 s statement timeout |
| `qed_lock_timeouts_total` (qed-web) | counter | `surface`: statements stopped after waiting 5 s for a lock |
| `qed_migrating` | gauge | 1 while the worker applies the migrations at start, 0 after |
| `qed_migration_failed_attempts_total` | counter | tries of the migrations that could not take their locks and were tried again |

Alerts to add in `stubbi/cloud`: no head signed for two intervals; `qed_jobs{state="queued"}`
growing for an hour with no `qed_runs_total` increase; a run share of `fault` above 20 % over an
hour; `verify-log` failing (run it as a CronJob); `qed_statement_timeouts_total` rising by more
than 10 in 10 minutes (searches people and agents cannot finish, or a database too busy to answer);
`qed_lock_timeouts_total` rising for more than 10 minutes (a table held longer than a migration
should hold it); `qed_migrating` at 1 for more than 10 minutes, or
`qed_migration_failed_attempts_total` rising by 3 or more in 10 minutes (a migration that cannot
take its locks, see the runbook).

Logs are JSON lines from `tracing`. OpenTelemetry traces are not wired yet.

## Runbook

- **A migration waits for its locks.** The worker applies the migrations before it takes jobs.
  `/metrics` and `/healthz` are up first: `/healthz` answers `migrating`, and `qed_migrating` is 1.
  A migration that cannot take its locks within its `lock_timeout` (3080: 2 s) rolls back whole,
  and the worker tries again after 5 s, doubling to 60 s, on a new connection, for up to 15
  minutes. Each try is a JSON `warn` line, "a migration could not take its locks; trying again",
  with `oldest_transactions`: the pid, age, state and query of the oldest open transactions. After
  15 minutes the worker logs an `error` and stops, and its restart starts the count again. To see
  who holds the tables now:
  `select pid, now() - xact_start as age, state, left(query, 120) from pg_stat_activity where datname = current_database() and xact_start is not null order by xact_start;`
  A long summary refresh or search ends by itself. A session left open in a transaction is ended
  with `select pg_terminate_backend(<pid>);`.
- **The log does not verify.** `qed-worker verify-log` names the first broken entry or the stored
  attestation that no longer matches. Stop the worker, keep the database as it is, and compare with
  the public mirror and the heads in Rekor. Do not repair rows by hand.
- **Jobs stuck in `running`.** Housekeeping releases expired leases every 15 seconds and marks the runs
  they left behind abandoned. A job stuck longer than its lease means no worker is running
  housekeeping.
- **Many faults.** Look at the reason of the first faulted step. Exit 137 is the out-of-memory
  killer: lower the class concurrency or raise the pod limit. A time limit means the class is wrong
  for the job.
- **Rotating the log key.** `qed-worker keygen`, store the seed in 1Password, deploy. The worker
  publishes the new key when it first signs; old heads keep their key id and stay verifiable.
- **Statement constants of older theorems.** Theorems recorded before migration 3080 have no
  statement constants, so `mentions:` cannot list them; `mentions_unsearched` on
  `GET /api/v1/theorems?mentions=…` says how many there are. Two daily paths fill them, without
  anyone's help. `serve` queues a `statement_constants` job each day (key
  `statement_constants:<secs>:<slot>`): it walks the listed theorems without constants, 500 per
  job, and copies them from a declaration of a project run with the same statement hash. Each job
  renews its lease, then queues its successor (keyed by its own id) in the transaction that
  completes it; a failed job is retried with backoff, and the next day's job walks again from the
  start. The last job's payload holds the totals (`filled`, `left`). The sweep
  `statement_constants` re-runs up to `QED_SWEEP_CONSTANTS_SIZE` candidates a day, in random
  order, whose listed theorems still have none. It leaves out a candidate with a newer QED run
  that passed or failed, so each is re-run once for this reason. A re-run that faulted recorded
  nothing, so the candidate is picked again, three times at most; after that the fault is for an
  operator. It picks only candidates whose run used a toolchain an environment of the worker
  serves: any other would be skipped, and a skipped candidate leaves every later sweep. Theorems
  of a retired toolchain keep no constants, so `mentions_unsearched` may stay above 0. Stored exports are not read: a project's export, about 330 MiB with
  `Init`, `Std` and `Lean`, is above `QED_KEEP_EXPORTS_UP_TO`.

## Local development

```
scripts/dev-db.sh                                   # or any Postgres; tests use DATABASE_URL
export DATABASE_URL=postgres://qed@127.0.0.1:5433/qed
qed-worker migrate
qed-worker ingest-catalogue … --limit 30
QED_CLASSES=S=0,M=1 qed-worker drain
qed-worker sign-head && qed-worker verify-log
```

The attack corpus needs a toolchain and an environment file. Run it once per toolchain profile;
on v4.36.0 the comparator counts, and only there does it decide a pair:

```
QED_TEST_ENV=/path/env-test-v4.33.1-core.json cargo test -p qed-verify --test attacks -- --test-threads=1
QED_TEST_ENV=/path/env-test-v4.36.0-core.json cargo test -p qed-verify --test attacks -- --test-threads=1
```

The same run checks that `COMPARATOR_PRIMITIVES` covers the list in the comparator's own source
(`Lake/CLI/Check.lean` of the environment's comparator toolchain), so a new toolchain that adds a
primitive fails there first.
