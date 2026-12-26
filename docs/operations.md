# Operations

How to run the worker and the verifier. The design is in [verification.md](verification.md). The
Kubernetes manifests live in `stubbi/cloud` (`deploy/apps/qed`); this page lists what they need from
the engine.

## Binaries

| Binary | Where it runs | What it does |
| --- | --- | --- |
| `qed-worker serve` | Deployment `qed-worker` in namespace `qed` | Declared projects (`QED_PROJECTS`), the job queue, run orchestration, sweeps, metrics. In production it holds no signing key |
| `qed-worker sign` | Deployment `qed-signer` in namespace `qed` | Head signing and Rekor anchoring, every `QED_HEAD_INTERVAL_SECS`. The only process with the signing key; it reaches only the database and Rekor |
| `qed-verify` | Step pods, and on a witness's own machine | The pipeline steps, the measuring shim, references, witness runs |
| `qed-export` | Step pods (verify image) | Writes NDJSON exports; one build per toolchain |

## Commands

```
qed-worker migrate                       apply migrations; the only command that does, run as
                                         the database owner
qed-worker serve                         wait for the migrations, then job loops, housekeeping,
                                         DOIs and reviews when enabled, /healthz, /readyz and /metrics
qed-worker drain                         run jobs until the queue is empty, then stop
qed-worker sign                          sign and anchor the head every QED_HEAD_INTERVAL_SECS
                                         until stopped; refuses to start without a key
qed-worker keygen                        new log signing key (prints the seed once)
qed-worker sign-head                     sign the head now and anchor it (needs the key and the
                                         signer's role: in production, run it in the qed-signer pod)
qed-worker verify-log                    re-check every link, every stored attestation, the latest head
qed-worker archive-native-release <release-id> --retain-until <RFC 3339 timestamp>
qed-worker submit-project --source-id … --repo … --commit … [--path …] [--comparator …] --environment …
qed-worker register-witness --key-id … --public-key … --name … [--url …] [--qed-operated]
qed-worker submit-witness-run <file>
qed-worker request-review --project … --name …   queue model reviews of one theorem
qed-worker limits show <account|plan:default>
                                         the limits in force and where each comes from
qed-worker limits set <account|plan:default> --<limit> <n> [--plan …] [--note …] [--by …]
                                         raise or lower limits; see "Limits per account"
qed-worker limits reset <account> [--note …] [--by …]
                                         clear an account's overrides: it gets its plan's again
qed-worker prioritize-batch <batch-id> --priority <0 to 1000>
                                         give the queued jobs of one verification batch another
                                         priority; lower runs first, and batch items queue at 120.
                                         Jobs that started keep theirs. For a qualification cohort
                                         (ADR 0047); in production, run it in the qed-worker pod.
                                         Below zero is for checks a person waits for
                                         (docs/verification.md, "Interactive checks")

qed-verify run --env <env.json> --spec <spec.json> --out <attestation.json> [--blobs <dir>]
qed-verify reference --env <env.json> --out <reference.json>
qed-verify inspect --export <file> <name>…
qed-verify witness keygen --out <key>
qed-verify witness run --env … --spec … --key … --out <signed.json>
```

`qed-verify run` exits 0 on pass, 1 on fail and 3 on fault.

The worker stores candidates from two places: the repositories declared in `QED_PROJECTS` and
`submit-project`. Outside sources submit through the verification-batch API (ADR 0017); the worker
has no importer of its own (ADR 0043).

## Archive a published native release

Run `archive-native-release` in a dedicated archive job after publication commits. The job reads
the canonical sealed attestation for the release's exact verification and frozen source revision.
The receipt names the release, verification, attestation seal, stored-byte digest, bucket, key,
version and originally recorded expiry (`retain_until`). The job reads back the bytes and
requires COMPLIANCE retention through the supplied date before it records the receipt. The
command output also reports the exact version's current expiry (`observed_retain_until`).
A retry reads the version from the receipt. A later expiry remains valid and leaves the original
receipt intact. Native publication continues independently of this command.

Each release has one database receipt. The archive normally reuses an existing version at the
content-addressed key. Hetzner does not support conditional PUT on versioned buckets. An upload
can finish after an ambiguous timeout and after a retry has found the key absent. Both attempts
can then create identical locked versions. Check the key's versions after a timeout before
retrying. Extra versions incur storage charges and remain locked through their own expiry.
Use the version in the receipt for restore.

A dedicated publisher job can run `qed-worker archive-pending-native-releases --limit 10`
with the same archive credentials and the approved positive `QED_ARCHIVE_RETENTION_DAYS`.
The batch accepts 1 to 100 releases. It walks published releases without receipts in publication
order, resumes after the previous selected batch, and wraps once to retry earlier releases.
The selection cursor advances in a transaction before external work. A failed release or stopped
process therefore cannot block later batches. The command continues through individual failures
and exits unsuccessfully if any selected release fails. Retries use the same per-release lock and
exact-version verification as the single-release command.

The dedicated archive database role needs `SELECT` and `UPDATE (published_at, release_id)` on
`native_evidence_archive_cursor`, in addition to its existing evidence-view and receipt grants.
Grant those cursor permissions through the deployment repository before enabling batch jobs.

The version must retain COMPLIANCE through the approved number of UTC days after the later of
its publication date and its stored version date. This gives late uploads a full retention term
and keeps the minimum fixed across retries of the same version.

- `QED_ARCHIVE_DATABASE_URL` uses a role with SELECT on `native_public_release_evidence` and SELECT
  and INSERT on `native_evidence_archive_receipts`. Grant the role access to these relations and
  their schema. It needs no access to candidates, private runs, logs, exports or account data.
- `QED_ARCHIVE_BUCKET`, `QED_ARCHIVE_ENDPOINT` (an HTTPS origin) and `QED_ARCHIVE_REGION` identify
  the dedicated final evidence bucket. The bucket needs versioning and default COMPLIANCE
  retention. The command copies only the committed release attestation to its SHA-256 key.
- `QED_ARCHIVE_ACCESS_KEY_ID` and `QED_ARCHIVE_SECRET_ACCESS_KEY` identify a dedicated archive
  writer. It needs exact-key listing under `sha256/`, object creation, object and version reads,
  and retention reads. Keep policy changes, retention writes and deletion outside this role.

## Limits per account

Every account has the same limits: those of the plan `default`. The owner raises one for an
account by hand, and every change is kept with who made it and why
(`migrations/0457_account_limits.sql`, `qed_core::db::account_limits`). A later plan, for pricing,
is a new row of `limit_plans`.

| Limit | `default` | Counted |
| --- | --- | --- |
| `api_requests_per_minute` | 600 | requests to `/api/v1` with the account's token or verification credential; each site process counts on its own |
| `mcp_requests_per_minute` | 300 | MCP requests with a credential; each site process |
| `drafts_per_hour` | 20 | new drafts in the last hour, from their rows; every upload also counts in each site process's hour |
| `batch_items_per_hour` | 100 | verification batch items accepted in the last hour, from their rows |
| `batch_bytes_per_hour` | 104857600 (100 MiB) | bytes of those batches |
| `batch_items_in_flight` | 10 | batch items queued or running, from their jobs |
| `check_requests_per_minute` | 600 | not yet: checks of submitted exports (ADR 0056) |
| `export_checks_in_flight` | 4 | checks of submitted exports started at once that try the lane, from their rows; batch items are not held by it (verification.md, "Checks of submitted exports") |
| `kernel_seconds_past_30s_per_month` | 0 | kernel CPU past 30 s a kernel of checks that ask for `kernel_time: "batch"`, reserved at each start and settled at its end, from `export_check_budgets` |
| `upload_bytes_per_day` | 1073741824 (1 GiB) | not yet: uploaded exports (ADR 0056, Work 7) |

0 refuses the action. The largest value of each is in its column's check; `limits set` refuses a
value outside it before it writes anything. A request without a credential counts against its
address, as before: 600 reads a minute, 300 MCP requests a minute, sign-in attempts and witness
runs. Those protect the site, not an account. A request with a credential counts against its
account and, as before, against its address too, so that a few accounts on one address get no
more from it than before. An account whose `api_requests_per_minute` (for the API) or
`mcp_requests_per_minute` (for MCP) is above its plan's counts against its account and not
against its address's reads or MCP requests: the way to let one client past an address's 600
reads a minute is to raise its account. Raising the plan raises no account above it. One
per-address count stays for every account: authentications, 600 a minute, of which a raised
account's successful ones do not count; past that, the address's authentications are refused for
the rest of the minute, the raised account's too.

**Batch access is a grant, and a limit is a separate step.** Only an account with an enabled
verification client grant can send batches (`issue-verification-token`, `docs/api.md`). Granting
access never raises a limit by itself, and raising a batch limit gives no access. The three batch
limits apply to granted accounts only.

Run the commands in the `qed-worker` pod. The site applies a change within 30 s: each process keeps
an account's limits that long. An account is its id or its handle: `alice` for the QED account
`qed:alice`, or the whole handle, such as `github:alice`. `--by` names who makes the change; it
defaults to `$QED_OPERATOR`, and a change without it is refused.

Worked example: the account `qed:verification-run`, which QED's verification run and throughput
benchmark send batches from, needs 100,000 batch items an hour.

```sh
kubectl -n qed exec deploy/qed-worker -- qed-worker issue-verification-token \
  --owner <account-id> --environment <environment-id> --by "the owner" --out - > qedv-token
kubectl -n qed exec deploy/qed-worker -- qed-worker limits set verification-run \
  --batch-items-per-hour 100000 --batch-items-in-flight 2000 \
  --batch-bytes-per-hour 10737418240 --api-requests-per-minute 6000 \
  --note "verification run and throughput benchmark, 100,000 items an hour" --by "the owner"
kubectl -n qed exec deploy/qed-worker -- qed-worker limits show verification-run
```

The first command grants access and leaves the limits alone; the second raises them. Raise the
items in flight and the bytes with the items: at 100,000 items an hour, 10 in flight or 100 MiB
an hour would refuse the batches first. Raise the API requests too: every batch post, status poll
and evidence read with the credential counts against `api_requests_per_minute`, and 100,000 items
an hour read one by one is about 1,700 a minute. Above its plan's value, the account's requests no
longer count against its address's reads. `limits set` prints each value before and after.
`limits reset verification-run --note "run over" --by "the owner"` takes the account back to its
plan. The account reads its own limits and use at `GET /api/v1/account/limits`.

The same in SQL, as the database owner, when the worker pod is not at hand. Keep the change with
it:

```sql
begin;
insert into account_limits (account_id)
select id from identities where handle = 'qed:verification-run'
on conflict (account_id) do nothing;
with prior as (
    select a.* from account_limits a join identities i on i.id = a.account_id
    where i.handle = 'qed:verification-run' for update
), raised as (
    update account_limits a
    set batch_items_per_hour = 100000, note = 'verification run', updated_at = now()
    from prior where a.account_id = prior.account_id
    returning a.*
)
insert into account_limit_changes (account_id, changed_by, old_values, new_values, note)
select raised.account_id, 'the owner', to_jsonb(prior) - 'updated_at',
       to_jsonb(raised) - 'updated_at', raised.note
from prior join raised using (account_id);
commit;
-- Every account on a plan without an override, at once:
with prior as (select * from limit_plans where name = 'default' for update),
raised as (
    update limit_plans p set drafts_per_hour = 30, updated_at = now()
    from prior where p.name = prior.name returning p.*
)
insert into account_limit_changes (plan, changed_by, old_values, new_values)
select raised.name, 'the owner', to_jsonb(prior), to_jsonb(raised)
from prior join raised using (name);
-- What an account gets, and where it comes from (a null override is the plan's):
select p.name as plan, coalesce(a.batch_items_per_hour, p.batch_items_per_hour) as batch_items_per_hour,
       a.batch_items_per_hour is not null as overridden
from (select id from identities where handle = 'qed:verification-run') i
left join account_limits a on a.account_id = i.id
join limit_plans p on p.name = coalesce(a.plan, 'default');
-- Who changed what, newest first:
select changed_at, changed_by, old_values, new_values, note from account_limit_changes
order by id desc limit 20;
```

`verification_clients.items_per_hour`, `in_flight` and `bytes_per_hour` are read by nothing since
0457; migration 0457 copied each client's values into `account_limits`. `limits set`, `limits
reset` and `issue-verification-token` copy the batch limits in force back into them, so a replica
on older code during a rollout enforces the same values. The SQL above does not; while a replica
on code older than 0457 still serves, update the three columns with it.

## Configuration of `qed-worker`

| Variable | Default | Meaning |
| --- | --- | --- |
| `DATABASE_URL` | required | Postgres. Each component connects with a login of its own: `qed-worker serve` as a member of `qed_worker_access`, `qed-worker sign` as a member of `qed_signer_access`, the site as a member of `qed_web_access`, and `qed-worker migrate` as the owner (see "Database roles") |
| `QED_WORKER_ID` | `worker-<commit prefix>-<random>` on releases, `worker-<random>` otherwise | Lease owner name, unique per replica. On a release the first 12 hex digits of the build commit in `GET /api/v1/status` under `workers[].name` show which build last took work at `last_locked_at`. An older worker can appear for a day after it stops. A claim does not prove the worker is still ready. |
| `QED_ENVIRONMENTS` | `/opt/qed/environments` | Directory of `env-*.json` files (toolchain, packages, kernels, profile, image digests) |
| `QED_ENVIRONMENT_IMAGES` | none | Kubernetes-only comma-separated `<id>=ghcr.io/stubbi/qed-env@sha256:<digest>` pins. Mount each signed image's `opt/env/<id>` subpath at `/opt/env/<id>` in the worker, and admit the same digest for steps. Worker refuses missing or incompatible library descriptors. |
| `QED_EXPORT_CHECKS` | none (off) | Environments, comma-separated ids, in which the worker records registry entries and registry modules from checked exports (ADR 0056, decision 6; "Registry entries" in verification.md). While it names none, nothing is written to the `registry_*` tables of `0450_registry_entries.sql` and every registry lookup finds nothing. On the site it also opens the check intake (`PUT /api/v1/exports/{sha256}`, `POST /api/v1/checks`, batch items of `kind: "export"`, the MCP tool `check_export`) in those environments, with the blob store of `QED_ARTIFACTS_BUCKET` or `QED_BLOB_DIR`; without a blob store the site keeps it off and logs why. While it names none, every request of that kind answers `export_checks_off`, the reads too, the MCP server does not list `check_export` and `get_check`, and nothing is recorded. While it names one, each site process sweeps hourly the uploads no check used for 7 days (`check_exports` rows; the bytes stay in the store), and idempotency keys, source rows (`check_sources`) and upload charges (`check_upload_charges`) older than that. Per account: `check_requests_per_minute`, `upload_bytes_per_day` and `export_uploads_at_once` in `account_limits` (600, 1 GiB and 1 by default; raise `export_uploads_at_once` with `update account_limits`, or insert the account's row, until `qed-worker limits` sets it). An upload waits up to 5 s for a slot, takes at most 120 s and sends at least 256 KiB in every 5 s; one stopped for its time or pace is charged its declared length (16 MiB without one). `QED_EXPORT_UPLOADS` uploads at once per site process (2 by default; docs/web.md), an account at most one less. A stopping site process waits up to 10 s for the checks it is making and recording. Outside the private FC trial and standalone account checks, leave it unset until ADR 0056's qualification gate passes for the environment. |
| `QED_DEFAULT_ENVIRONMENT` | none | Environment for candidates that name none |
| `QED_PROJECTS` | none | Repositories to verify at pinned commits, one per line: `<repository> <commit> <environment> [<cost class>] [path=<directory>] [licence=<SPDX id>] [name=<Name>]`. The cost class defaults to `M`. `path=` names the Lake project's directory (ADR 0009). `licence=` is recorded on a project that has none yet. `name=Mathlib` lists the repository under the registered project `mathlib`, shown as `Mathlib`. In lower case the name must follow ADR 0004's rule for registered names (a-z, 0-9 and `-`, no ending of `-` and 12 hex digits), and it cannot be combined with `path=`. A repository that already has a project keeps it, so give the name on its first line. At start the worker stores them under the source `repositories` and queues runs for the new or changed ones. A malformed line stops the worker at start |
| `QED_BLOB_DIR` | `/var/lib/qed/blobs` | Local blob store directory |
| `QED_ARTIFACTS_BUCKET`, `QED_ARTIFACTS_REGION` (`nbg1`), `QED_ARTIFACTS_ENDPOINT`, `QED_ARTIFACTS_PREFIX` | none | S3-compatible blob store; used when the bucket is set. Credentials from `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` |
| `QED_STAGING_BUCKET` | `QED_ARTIFACTS_BUCKET` | Bucket for Kubernetes transfers under `tmp/runs/`. Uses the artifacts endpoint, region and AWS credentials. Configure expiry for temporary objects |
| `QED_LOG_SIGNING_KEY_FILE` | none | The log signing key as a PKCS#8 PEM file, as stubbi/cloud mounts it from the 1Password item `qed-log-signing` |
| `QED_LOG_KEY` | none | The same key as the base64 of its 32-byte seed (`qed-worker keygen`), for local runs. Without either no head is signed |
| `QED_REKOR_URL` | none | `https://rekor.sigstore.dev`, or `memory` for tests; unset means no anchoring |
| `QED_EXECUTOR` | `kube` inside a cluster, else `local` | `local` (bubblewrap) or `kube` |
| `QED_SANDBOX` | `bwrap` | Local sandbox; `none` only for tests on machines without bubblewrap |
| `QED_WORK_ROOT` | `/var/tmp` | Where runs make their work directories. With the Kubernetes executor an absolute path outside `/tmp`, on a volume of its own that holds a run's files and its staged archives. `qed-worker serve` takes it as its own: it keeps `.qed-worker.json` there and removes what earlier workers left (see "Health") |
| `QED_CLASSES` | `S=2,M=1,L=1,XL=0` | Concurrent jobs per cost class. Omitted and zero classes are parked |
| `QED_ELASTIC_SMALL_CLASSES` | unset (off) | Opt-in `on`: the same positive class counts become reservations in one worker-local task pool. Only S verify jobs may borrow idle slots. The global verify cap is the smaller of the summed class count and measured room; no class is unparked. See Scheduling in verification.md before changing this setting |
| `QED_MAX_RUNS` | unset (the quotas decide) | The most verify runs at once across workers, batch and interactive together, 1 to 256, whatever room the `qed-verify` quotas leave. A library replay root counts as one of them. Slots are no runs and do not count against it; slots leave room for this many runs, each at its full need, and need it: with slots on and this unset the worker does not start. Set it when the quota is raised for slots, so that the runs stay within the node budget (stubbi/cloud#435). See "Waiting for room" in verification.md |
| `QED_INTERACTIVE_RESERVED_RUNS` | `0` | Runs held for checks a person waits for (ADR 0055, decision 1), 0 to 32, across workers: course checks and drafts sent from the workspace, the API or MCP. Batch verify work leases the room less this many runs, a batch run taken up after a stop (ADR 0053) included; checks may take any free run. A held run stays empty while no check waits, so each costs batch work a run unless the `qed-verify` quota grows by a run with it. 0 holds none: checks borrow free slots as before. See "Room held for checks" in verification.md |
| `QED_EXPORT_CHECKS` | unset (off) | Environment ids, separated by commas, in which QED checks submitted exports instead of compiling (ADR 0056). Unset or empty names none: the intake refuses every such request with `export_checks_off` and the worker starts no check loop. Except for standalone account checks, name an environment only once ADR 0056's qualification gate passed for it and its reader, slots and kernels' export input are in the build. See "Checks of submitted exports" in verification.md |
| `QED_FC_QUALIFICATION_OWNERS` | unset | Required on web and worker when serving FC. Use the same one or two comma-separated account UUIDs. Only fresh private requests from these accounts run. Remove FC from the served environments before unsetting this list. |
| `QED_EXPORT_NAME_TABLES` | unset | Worker only. Comma-separated `<environment-id>:<image-sha256>:<table-sha256>` pins. Both digests are 64 lowercase hex digits. Mount each reviewed table at `/opt/qed/name-tables/<environment-id>.bin` on an immutable read-only volume for the worker's entire lifetime. Replace by rolling out a new worker. The worker checks file identity before reading and caches its digest by path, size and modification time. When export checks are enabled, startup checks every served table against its pin before taking jobs. A missing table, a digest mismatch or a malformed or repeated pin stops startup. With export checks disabled the setting is ignored. This setting does not enable checks. |
| `QED_FC_WARM_IMPORTS` | unset (off) | Worker setting for private qualification or standalone account checks. A JSON list of ordered public library module names, or an array of up to 512 such lists (96 KiB total, 16 KiB per list). Only exact matches request pools. With FC listed in `QED_SLOT_ENVIRONMENTS` and positive slot share, every eligible private trial request tries resident pools. Ordinary runs retain their configured sample. Requires the FC export profile, an independently pinned table, matching environment and verifier images, FC slot sampling and a 30 s CPU limit. Leave unset outside controlled qualification or the standalone account service. |
| `QED_EXPORT_CHECK_RUNS` | `4` | Checks of submitted exports one worker runs at once, 1 to 64; checks that ask for `kernel_time: "batch"` take at most a quarter of them, at least one. Each running check counts as a verify run in the room the worker leases. Only read while `QED_EXPORT_CHECKS` names an environment |
| `QED_STEP_MEMORY_BY_ENVIRONMENT` | the measured table | What each step of a standalone source that imports nothing requests, by environment and role: `<environment>:<build\|export\|kernel>=<memory>,…` (512Mi to 64Gi each) replaces the measured table in `crates/qed-worker/src/step_memory.rs` (1Gi for each role in `v4.36.0-core` and `v4.33.1-core`; a request below `QED_STEP_MEMORY_MIN` is raised to it), `off` turns it off. Other runs, roles and environments keep `QED_STEP_MEMORY`. A step over its request runs once more at `QED_STEP_MEMORY`, then faults. See "Step memory by environment" in verification.md |
| `QED_LEASE_SECS` | 120 | Job lease; renewed every third of it until the run's record is written. A job whose worker was killed is queued again once its lease runs out; the first 20 times use no attempt (`jobs::MAX_INTERRUPTIONS`) |
| `QED_SHUTDOWN_GRACE_SECS` | 25 | Seconds the worker waits for running jobs after SIGTERM or SIGINT. It stops claiming jobs at once, and starts no registry publication, DOI or paid review more; housekeeping and the metrics go on while the jobs drain. A second signal ends the wait at once, and a stop for a loop that failed waits at most 25 seconds. After the wait it aborts the jobs still running, puts them back without using an attempt (each counts an interruption), and removes their work directories, which takes at most 30 seconds more. With `QED_ADOPT_SECS` above 0 their runs are suspended and keep their step Jobs and volumes for the next worker (ADR 0053); otherwise the worker deletes them. Then the process exits, also while a local verification step still runs in a thread. Production sets it so that a release lets the runs under way end on the worker that started them: a run taken up by the next worker repeats its steps in the worker's own process, and repeats every step when the release moved the verifier pin, which changes each step's identity. Keep it plus that tail, and any later stop work, below the pod's `terminationGracePeriodSeconds` (stubbi/cloud `deploy/apps/qed/worker.yaml`) |
| `QED_ADOPT_SECS` | 1800 | With the Kubernetes executor, how long the run of a job whose worker stopped (told to, or killed, once its lease ran out) waits to be taken up with its step Jobs and volume (ADR 0053). The next worker that claims the job resumes the run under its id: each attempt of a step that ended is read from the run's journal, and each step Job that still runs is followed and used if it exits 0, when its identity matches the attempt a fresh run would make; anything else runs again. Kept step Jobs stay `QED_ADOPT_SECS` after they end, besides the ordinary time to live. A suspended run that nobody took up is abandoned after this long, and the reaper removes what it left. 0 turns adoption off: a stop deletes its runs' Jobs and volumes as before. At most 86400 |
| `QED_ROOM_WAIT_SECS` | 21600 | The wait budget before a job ends `failed` and its candidate `fault` with the reason. It ends if its next backoff would exhaust that budget. Only the time refusals took counts, never time queued behind other jobs ([verification.md](verification.md), "Waiting for room") |
| `QED_HEAD_INTERVAL_SECS` | 3600 | Head signing interval; each pass validates the full chain and writes at most eight heads separated by at most 4,096 entries. At most twelve durable Rekor attempts per rolling hour in every mode. A real Rekor endpoint requires at least 3600 seconds until explicit faster opt-in. |
| `QED_FAST_SIGNING_CADENCE` | off | `on` requires exactly `QED_HEAD_INTERVAL_SECS=300` and configured Rekor. At most one logical anchor attempt per pass. Enable only after the capped signer has replaced the older binary for at least one hour and the external rate is explicitly approved. |
| `QED_HTTP` | none (off) | `/healthz` and `/readyz` for the kubelet, for example `0.0.0.0:8080` (see "Health") |
| `QED_METRICS` | none (off) | `/metrics` and both worker probes, for example `0.0.0.0:9090` |
| `QED_KEEP_EXPORTS_UP_TO` | 256 MiB | Store exports up to this many bytes in the blob store |
| `QED_ANALYSIS` | `child` | Where a pair's exports are parsed: `child`, a child process of the worker's own binary (see "Memory"), or `in-process`, in the worker, one pair at a time |
| `QED_FC_POST_SEAL` | 0 | Set to 1 after migration 0476 and a full handover to compatible workers. Seal ordinary FC statement pairs before the optional readers. See ADR 0060. Set to 0 and drain diagnostic reservations before rolling back to older workers. |
| `QED_ANALYSIS_MEMORY_MIB` | 1024 | Address space of each analysis child, 256 to 1048576. A child that runs out faults its run's `analyze` step, or the export kernel steps when it was writing their files |
| `QED_ANALYSES_AT_ONCE` | 1 | Analysis children at once. Raise it only when this many times `QED_ANALYSIS_MEMORY_MIB` fits in the container's memory limit beside the worker's own (see "Memory") |
| `QED_MODULE_CACHE_SECS` | 120 | Seconds a run may spend storing and recording its compiled modules for reuse, including database waits, after its verdict is recorded |
| `QED_PISA_URL` | none | PISA client, off when unset; never a verdict source |
| `QED_VERIFY_NAMESPACE`, `QED_VERIFY_IMAGE`, `QED_VERIFY_RUNTIME_CLASS` | `qed-verify`, none, `gvisor-qed` | Kubernetes executor: where Jobs run, the verifier image by digest, the RuntimeClass |
| `QED_VERIFY_PULL_SECRET` | none | Optional Secret name for kubelet image pulls from an authenticated registry |
| `QED_VERIFY_POOL`, `QED_VERIFY_PRIORITY_CLASS` | `sciencehub.sh/pool=qed-lean`, `qed-verify` | The node selector and toleration of the QED Lean pool; the Jobs' priority class, which must be at or above the cluster autoscaler's expendable cutoff (-10 by default) so that a waiting Job starts a node |
| `QED_VERIFY_VOLUME_SIZE`, `QED_VERIFY_STORAGE_CLASS` | `20Gi`, the cluster's default | Each run's PersistentVolumeClaim |
| `QED_STAGE_CODEC` | `raw` | Staging wire encoding; keep raw until the matching verifier image and gzip mode have been qualified (ADR 0034). Only trusted worker configuration can select `gzip1` |
| `QED_STAGE_CODEC_CANARY` | unset | Proposed `gzip1` trial for the runs `QED_SHARED_MODULE_REPLAY` selects with `canary:` or `env:`, with the Kubernetes executor and global raw staging. Leave unset outside reviewed production qualification (ADRs 0034, 0047). |
| `QED_COMPARATOR_DERIVE_CANARY` | unset | Proposed exact qualified verifier image reference, for the advisory Statement pairs `QED_SHARED_MODULE_REPLAY` selects with `canary:` or `env:`, on Kubernetes (ADR 0035). A different verifier pin or an unselected run keeps the established path. A reference other than `QED_VERIFY_IMAGE` is logged at start and sets `qed_fast_path_inactive`; requalify the new verifier and update the reference, or remove it (ADR 0047). |
| `QED_PAIR_READERS_PRESTAGE_CANARY` | unset | Proposed `on` trial for the Statement pairs `QED_SHARED_MODULE_REPLAY` selects with `canary:` or `env:`, with only advisory export readers and comparator, on Kubernetes (ADR 0037). Batches the two prepared input roots without changing reader mounts. |
| `QED_FIRST_PLACEMENT_SPREAD_CANARY` | unset | Placement-only Kubernetes trial (ADR 0041). Up to three exact `environment-id:library-image-sha256:pair-input-sha256` tuples or `source-core:v4.36.0-core:verifier-image-sha256:source-revision-sha256` tuples, comma-separated. Do not mix modes. Leave unset until a reviewed, bounded qualification. Only the first selected Job has hard trial anti-affinity. |
| `QED_WARM_PLACEMENT_CANARY` | unset | Proposed `on` trial for the runs `QED_SHARED_MODULE_REPLAY` selects with `canary:` or `env:`, on Kubernetes (ADR 0036). A soft preference for nodes where the selector's library image is warm; no reservation. |
| `QED_FAST_TERMINAL_POLL_CANARY` | unset | Proposed `on` trial for the runs `QED_SHARED_MODULE_REPLAY` selects with `canary:` or `env:`, on Kubernetes (ADR 0038). Bounded faster Pod status reads after clean log EOF only. |
| `QED_EARLY_READER_SEED_CANARY` | unset | Proposed `on` trial for the runs that get the advisory reader batch and the comparator derivation (ADR 0039). Predicts configuration files only in the initial checked archive; ordinary later preparation remains authoritative. |
| `QED_STEP_MEMORY`, `QED_STEP_CPU` | `14Gi`, `1` | A step's memory (requested at the limit) and CPU request. Every step requests `QED_STEP_MEMORY` except the advisory export kernels, which request their measured need (ADR 0024) |
| `QED_STEP_MEMORY_MIN` | `1Gi` | The least a step with a measured need requests; set it to `QED_STEP_MEMORY` to give every step the same |
| `QED_PAIR_GROUP_SIZE` | `1` (off) | Members of a pair group, 1 to 100 (ADR 0046). Above 1 the worker groups first attempts of one account's private statement pairs in the environments of `QED_PAIR_GROUP_ENVIRONMENTS`. With the Kubernetes executor each batch runs in one pod, its members one after another (ADR 0046, decision 3); the worker refuses a size above 1 with an executor whose batches do not share a pod, and a size whose batch pods' one copy back (128 MiB a member against `QED_VERIFY_MAX_OUTPUT_BYTES`) or the work directory (256 MiB a member, one group run per slot of `QED_CLASSES`, beside one run alone's copy back of 2 × `QED_VERIFY_MAX_OUTPUT_BYTES`, against 20 GiB) cannot hold: 6 with production's 8 slots and 4 GiB. Members' logs of shared batches take at most 1 GiB of the worker's `/tmp` |
| `QED_PAIR_GROUP_ENVIRONMENTS` | empty | Comma-separated environment ids whose pairs may be grouped; required above size 1, and each must be one the worker has |
| `QED_PAIR_GROUP_WINDOW_SECS` | `30` | Longest wait of a group's batch for more members, 1 to 600 |
| `QED_PAIR_GROUP_SETTLE_MS` | `2000` | Quiet time after which a group's waiting batches start, at most the window |
| `QED_PAIR_GROUP_STEP_SECS` | `600` | A member command's limit in a batch pod, 60 to 1800; a member's limit is the lesser of this and its own. A member that reaches it before its own runs its pair again alone with the full limits. A batch pod may take the sum of its members' limits, 15 s each beyond them and 300 s for its start |
| `QED_SLOT_ENVIRONMENTS` | empty (off) | Comma-separated environment ids whose kernel steps ready slots may serve (ADR 0055, Work 4; verification.md, "Slots"). Empty, or `QED_SLOT_SHARE` at 0, makes no slot pod: every step runs as a Job, as before. With slots on, `QED_MAX_RUNS` must be set. An empty `QED_SLOT_*` setting counts as unset. Kubernetes only |
| `QED_SLOT_SHARE` | `0` | Percentage of runs, 0 to 100, picked by a hash of the run id, whose steps slots may serve. Raise it in steps while the slot metrics stay clean |
| `QED_SLOT_READY` | `1` | Ready slots a pool in use keeps at least, up to 16. A pool keeps more when steps arrive faster than it refills (the rate over 5 minutes times the refill time). The account checks' pair keeps at least two in each pool ("Standalone verification for all accounts") |
| `QED_SLOT_MAX` | `12` | Slot pods, ready and busy, the worker holds, up to 64. Each counts against the `qed-verify` quota as a pod that requests `QED_SLOT_CPU` and `QED_SLOT_MEMORY`, and a memory limit of at most `QED_SLOT_LIBRARY_MEMORY`; the room for runs counts them as taken |
| `QED_SLOT_LIBRARY_MEMORY` | `QED_SLOT_MEMORY` | The memory limit of a slot that imports more of the library than `Init` before its request comes, at least `QED_SLOT_MEMORY`, which it still requests. The room for runs then counts each new slot at this limit |
| `QED_SLOT_MEMORY`, `QED_SLOT_CPU` | `1Gi`, `500m` | A slot pod's memory request, which is its limit too unless `QED_SLOT_LIBRARY_MEMORY` raises that, and its CPU request (limit 2). A command that reaches the memory runs again as a Job; a step that asks for more (an advisory kernel's export memory) runs as a Job without trying a slot |
| `QED_SLOT_INPUT_MIB` | `64` | The most a step's inputs may weigh in a slot, 1 to 256 MiB; a heavier step runs as a Job. The worker sends inputs one 1 MiB frame at a time and holds at most 64 MiB of slot inputs at once |
| `QED_SLOT_STEP_SECS`, `QED_SLOT_CPU_SECS` | `60`, `30` | Wall and CPU seconds a slot's command may take (ADR 0056: 30 s of kernel CPU). A command that reaches either runs again as a Job with the step's own limits |
| `QED_SLOT_MAX_AGE_SECS` | `600` | A ready slot older than this, at least 60, is deleted and replaced |
| `QED_SLOT_IDLE_SECS` | `900` | A pool no step asked of for this long keeps no ready slot, except the account checks' pair, which never idles |
| `QED_SLOT_PENDING_SECS` | `120` | Seconds the worker waits for its own slot pod to finish preparation, 10 to 600. It deletes the pod on timeout and makes another. A different worker waits the full 600 s before deleting a pending pod, since the pod's `activeDeadlineSeconds` only counts from its start |
| `QED_SHARED_MODULE_REPLAY` | `off` | Operator-only shared replay rollout (ADR 0026). `canary:<environment-id>:<library-image-sha256>:<pair-input-sha256>[,<pair-input-sha256>…]` matches exact pairs in the pinned library: one, or a cohort of up to 128, comma-separated, with optional spaces after a comma. Nothing else gets the fast path while it is set (ADR 0047). `env:<environment-id>:<library-image-sha256>` matches every pair run in that environment with that admitted library image, and no project, source or other environment (ADR 0047). `all` only after documented qualification. The settings that name this one follow its `canary:` or `env:` scope. A scope whose library is not in `QED_ENVIRONMENT_IMAGES` is logged at start and sets `qed_fast_path_inactive`. Older kernels always replay per module. |
| `QED_LIBRARY_REPLAY`, `QED_LIBRARY_REPLAY_MEMORY`, `QED_LIBRARY_REPLAY_RUNS` | unset | Retired with the library replay (ADR 0058): QED no longer replays library images, so they change nothing. A worker that finds one set to anything but empty or `off` logs a warning naming it and starts as usual. Remove them from the deployment. |
| `QED_REPLAY_MEMORY_CANARY` | unset | Proposed 5Gi trial for counted shared module replay in the runs `QED_SHARED_MODULE_REPLAY` selects with `canary:` or `env:`, with a 10Gi full limit. Any unsuccessful 5Gi attempt runs again in full at 10Gi, and only that result decides the check. Leave unset outside reviewed production qualification (ADRs 0026, 0047). |
| `QED_RUN_STEPS` | `1` | Steps of one run at once, where their inputs are ready (ADR 0024). A run then holds up to this many pods |
| `QED_RUN_MEMORY` | `QED_STEP_MEMORY` | What the steps of one run that run at once request together. At least `QED_STEP_MEMORY`, which the worker checks at start; at most what one node of the pool has free, since the steps share the run's volume and so its node |
| `QED_VERIFY_MAX_OUTPUT_BYTES` | 4 GiB | The most a step's outputs may weigh when they are copied back to the worker; fewer than 1,024 chunks of 64 MiB. A batch pod's members are copied back together, so it bounds what they wrote together, an export of up to 83 MB each |
| `QED_DOI_ENABLED` and the DataCite settings | off | [dois.md](dois.md) |
| `QED_REVIEWS_ENABLED` and the provider settings | off | [reviews.md](reviews.md) |

## Verify an artifact backup snapshot

Run `qed-worker backup-manifest --snapshot-id <uuid> --expected-seq <sequence>
--expected-head <digest> --public-key-file <file> --out <new-file>` against an
independently restored database. Set `QED_BACKUP_DATABASE_URL` to a read-only identity.
It reads signed heads, Rekor anchors, log entries, completed verification attestations and
step log references. The public-key file contains the base64 QED Ed25519 public key.
Take the expected sequence, hash and public key from trusted inputs outside the restore.

The command verifies the pinned signature, the recorded anchor against public Rekor, and each
entry and sealed attestation through the expected sequence. The private JSON output contains
the snapshot ID, signed sequence and head, and sorted unique stored-byte SHA-256 addresses
for attestations, stored exports and step logs in that signed prefix. The sealed attestation
supplies a step's log address even if the worker could not record its progress in Postgres.
The command rejects a completed step log reference that conflicts with the attestation.
`--max-objects` defaults to 1,000,000. The command fails without writing a final manifest
if a check fails or the limit is exceeded. The archive restore compares each address against
the bytes read from its recorded object version.

## What the Kubernetes manifests need

- **Namespaces.** `qed` for the worker and the site; `qed-verify` for step pods.
- **RBAC.** A Role in `qed-verify` lets the worker manage Jobs and claims and read pods, pod logs,
  events and ResourceQuotas (`list`). It has no access to Secrets or `pods/exec`. Without
  ResourceQuotas the worker leases verify jobs without regard to the quota, and
  `qed_verify_run_slots` is -1.
- **Quota.** The `qed-verify` quota decides how many runs may run at once, across workers: the
  least, over claims, pods, memory and CPU, of what it leaves for one run's volume and parallel step budget. Other
  pods in the namespace count against it. The worker reads it; it needs no setting of its own.
- **Step pods.** RuntimeClass `gvisor-qed` on the tainted QED Lean pool. The verifier image is
  public. The production manifests still require a pull Secret for the kubelet (ADR 0007).
  Containers receive neither a service account token nor a Secret. The step specifies CPU and
  memory requests, a memory limit and 1 GiB of ephemeral storage requested with an 8 GiB limit.
  Each `emptyDir` has a `sizeLimit`.
- **Slot pods** (ADR 0055, Work 4; on only with `QED_SLOT_ENVIRONMENTS` and `QED_SLOT_SHARE`).
  Bare pods named `qed-slot-…`, labelled `qed.so/step: slot`, under the same RuntimeClass, pool,
  priority class and security as step pods, with one container `slot` that has `stdin` and
  `stdinOnce`, no TTY, `restartPolicy: Never`, and no volume but an admitted environment image.
  The worker's Role needs `pods` `create`, `get`, `list`, `watch` and `delete`, and `pods/attach`
  `create` and `get`. The admission policy `qed-verify-sandboxed` admits them (stubbi/cloud#494).
  Each slot pod is used once, so drop the per-pod series of `qed-slot-.+` pods from the
  `kube_pod_status_phase` and `kubelet-cadvisor-qed-verify` scrapes before a large share. A worker
  deletes its own slot pods when it stops. During a rollout another worker can still be using its
  slots, even reading the exit of a finished pod. Each refill gives another worker's pending slots
  600 s to start. For a started pod the refill waits for its own `activeDeadlineSeconds` to pass,
  measured from the reported start or, if absent, from 600 s after creation. Install this cleanup
  on both workers before running slots during overlapping deployments. Older workers delete other
  workers' slots on startup.
- **Work volume.** One claim per run. Each step mounts its inputs and outputs by `subPath`.
  The worker exchanges files with it through `collect` Jobs using pre-signed URLs.
- **NetworkPolicies.** Default deny in `qed-verify`. Pods labelled `qed.so/step: fetch` can reach
  the named git and package hosts. `collect` can reach the named storage host. `build` and
  `replay` have no egress.
- **Secrets** (1Password items, as stubbi/cloud names them): the database URLs, one per
  component (see "Database roles"), `qed-log-signing` (`qed-signer` only), `qed-object-storage` (the S3 keys of the
  artifacts bucket), `qed-app` (`QED_SECRET`); with DOIs or reviews on, `qed-datacite`,
  `qed-anthropic` and `qed-openai` (worker only).
- **Buckets.** One for blobs (logs, attestations, exports), versioned; one public bucket for the log
  mirror.

## Database roles

The schema's owner runs migrations and nothing else. Three access roles without login hold the
privileges of the components ([ADR 0016](decisions/0016-database-roles.md),
`migrations/0401_access_roles.sql`):

| Access role | Used by | May |
| --- | --- | --- |
| `qed_web_access` | `qed-web` | read every table; write only the tables its code writes (the list is in the migration); refresh the summary views |
| `qed_worker_access` | `qed-worker serve`, `drain` and the one-off commands | read every table; write the tables that are not evidence; append to `verifications`, `declarations`, `statements` and `log_entries` |
| `qed_signer_access` | `qed-worker sign`, `sign-head` | read the log, its heads, anchors and keys; append heads, anchors and keys |

CloudNativePG makes the roles and a login that is a member of each, with passwords from
1Password. Nobody but the owner may update or delete evidence. `qed-worker migrate` runs as the
owner in a Job before a release's pods start. The site, the worker and the signer wait up to 90
seconds for the migrations their binary embeds, then stop with an error that names the missing
versions. A table added by a later migration is readable by the site and writable by the
worker by default. A migration that adds a table the site writes grants it there; one that adds
an evidence table revokes the worker's writes.

Each worker and each site process holds one connection of its own pool for `LISTEN`: the worker's
on `qed_interactive_job`, the site's on `qed_check` (migration 0441). Neither adds a connection to the budget of `max_connections`. Notifications need
no privilege, and the triggers that send them run as the role whose write fires them. `LISTEN`
needs none either: any role that can connect, the signer's included, can hear the ids of queued
interactive jobs and of private candidates whose state changed, and when. The ids give no access
to what they name. The worker's listener reads no payload and could do without it; the tests tell
their own notifications from those of other tests by it. The site's streams need the candidate's
id: without it every open stream would read its check again on each change of any check.

## Metrics

| Metric | Type | Labels |
| --- | --- | --- |
| `qed_runs_total` | counter | `result` |
| `qed_run_seconds` | histogram | |
| `qed_step_seconds` | histogram | `kind`, `verdict` |
| `qed_kubernetes_phase_seconds` | histogram | `kind`, `verdict` (initially announced step verdict), `phase` |
| `qed_jobs` | gauge | `kind`, `state` |
| `qed_queue_oldest_queued_seconds` | gauge | |
| `qed_queue_snapshot_unixtime_seconds` | gauge | |
| `qed_log_head_seq` | gauge | |
| `qed_log_head_signed_timestamp_seconds` | gauge | |
| `qed_log_oldest_unsigned_timestamp_seconds` | gauge | |
| `qed_log_oldest_unanchored_timestamp_seconds` | gauge | 0 when every signed head is anchored in Rekor |
| `qed_module_reuse_total` | counter | `outcome`: `reused`, `built`, `refused`, `error`, `rebuilt` (a run that re-checks a verdict) (ADR 0023) |
| `qed_modules_recorded_total` | counter | `visibility` |
| `qed_module_rebuilds_total` | counter | `bytes`: `same` or `different`. A module built again under a key that has a record; `different` is a build that is not reproducible or a wrong record, and the worker logs its key |
| `qed_room_waits_total` | counter | `outcome`: `queued` (put back without using an attempt) or `ended` (the next backoff would exhaust `QED_ROOM_WAIT_SECS`) |
| `qed_export_checks_running` | gauge | `path`: checks of submitted exports whose job runs, read every 5 s (verification.md, "Checks of submitted exports") |
| `qed_export_checks_waiting` | gauge | `wait`: `room` (a place in the cluster) or `cap` (the account's cap of checks in flight); `path` |
| `qed_export_check_counted_seconds` | histogram | `path`: time from a check's request to its counted result, every wait included |
| `qed_export_check_refusals_total` | counter | `at`: `intake` (the site) or `check` (the worker); `code` |
| `qed_export_check_room_waits_total` | counter | Attempts whose kernels the cluster had no room for: the check's job went back to wait for room |
| `qed_export_check_queue_moved_total` | counter | Queued checks past their deadline whose wait was the cluster's: their deadline moved on |
| `qed_runs_taken_up_total` | counter | `outcome`: `resumed` (the run of a job whose worker stopped went on under its id, with the step Jobs it left), `abandoned` (the job's claim could not take it up: too late, another environment, inputs that changed, or Jobs that could not be read) or `expired` (housekeeping abandoned a suspended run after `QED_ADOPT_SECS`) (ADR 0053) |
| `qed_step_attempts_adopted_total` | counter | `from`: `journal` (an attempt of a run taken up read from its journal instead of running again), `job` (a step Job a stopped worker left, followed to its end) or `orphan` (such a Job no step took up, deleted). Every label is exposed at zero from start-up (ADR 0053) |
| `qed_pair_group_members_total` | counter | Members that started in a pair group (ADR 0046) |
| `qed_pair_group_reruns_alone_total` | counter | Members of pair groups that went back to the queue to run alone because a batch sharing a sandbox gave one of their commands no outcome of their own (ADR 0046); over `qed_pair_group_members_total`, the share that ran again alone |
| `qed_elastic_borrowed_claims_total` | counter | Small verification leases that borrowed a slot on this worker |
| `qed_elastic_borrowed_slots` | gauge | Global running S jobs above their reservation at the last queue snapshot. -1 while disabled or not yet measured; do not sum across worker replicas |
| `qed_jobs_waiting_for_room` | gauge | Queued jobs that wait for room: put back by a refusal, or ready verify jobs of a class whose current reading has no room |
| `qed_jobs_waiting_for_room_longest_seconds` | gauge | The longest wait for room among them as the limit counts it: the time refusals took; 0 when none |
| `qed_verify_run_slots` | gauge | Verify runs the quotas of `qed-verify` leave room for across workers, or -1 when unknown or no quota applies |
| `qed_verify_run_slots_by_resource` | gauge | `resource`: the same for each quota resource a run needs |
| `qed_verify_left_behind` | gauge | `resource`: what the quota counts that no running run holds; claims and pods by number, memory in bytes, CPU in millicores |
| `qed_verify_room_read_timestamp_seconds` | gauge | When the worker last read the quotas; 0 before the first |
| `qed_verify_room_held_outside_qed` | gauge | 1 when the quotas leave room for no run and no QED verify job runs (a sweep or ingest job does not count); 0 otherwise. Set after each reading is recorded |
| `qed_verify_lease_budget` | gauge | Verify runs the job loops may lease across workers, including the cap from `QED_MAX_RUNS`. On Kubernetes this is 0 until the first successful quota read. A value of -1 means no limit |
| `qed_interactive_notifications_total` | counter | Notifications of a queued interactive verify job the worker's listener received |
| `qed_interactive_listening` | gauge | 1 while the worker listens for new interactive verify jobs, 0 while its job loops only look every 2 s |
| `qed_step_memory_sized_total` | counter | `environment`, `role`: steps of a small source run that requested their role's memory from the step memory table |
| `qed_step_memory_retries_total` | counter | `environment`, `role`: such steps that ran once more at `QED_STEP_MEMORY`, ended for memory or by a runtime error that may be such an end |
| `qed_worker_start_time_seconds` | gauge | When this worker process started |
| `qed_worker_starts_total` | counter | `reason`: starts of a worker on this pod's work volume, this one included, by why it started (see "Health"). Every reason is exposed at zero from start-up |
| `qed_worker_loop_progress_timestamp_seconds` | gauge | `loop`: when each loop last made a pass: `housekeeping`, `room`, and `jobs-<class>` or `jobs-elastic`. A job loop whose slots are all busy still passes every 30 seconds |
| `qed_worker_task_panics_total` | counter | `task`: `job` (the job is recorded as failed with what the panic said, and uses its attempt), `loop` (a loop the worker cannot do without; the worker stops), or a side loop that starts again: `metrics`, `registry-publication`, `registry-retry`, `trust`, `cache-routes` (the identical-input cache's routes, docs/verification.md), `signing` (see "Health"). Every task is exposed at zero from start-up |
| `qed_worker_resident_memory_bytes` | gauge | `at`: `now` (`VmRSS`) or `peak` (`VmHWM`) of the worker process, read at each scrape (see "Memory") |
| `qed_verify_staging_failures_total` | counter | `phase`: `prestage`, `reader_prestage`, `in` or `out`; `cause`: `storage` (a request to the staging bucket failed, the worker's own or the `collect` Job's), `outputs` (what the step left cannot be archived: a name that is not UTF-8, a file or outputs over the limit; the `collect` Job exits 4, or the worker refuses the archive), `volume` (the `collect` Job could not read or write the volume, exit 5), `collector` (the `collect` Job did not start, did not finish, or failed some other way) or `other` (an archive or index that does not check out, the worker's disk, the API server). Each is a copy to or from a run's volume that did not complete and faulted its step. A submitted file can cause `outputs` and `volume`, for example with a file it names in bytes that are not UTF-8 or makes unreadable; only `storage` says the bucket is unwell. A lost copy back after a step that exited non-zero is not counted: that step is judged by its exit code. Every pair of labels is exposed at zero from start-up |
| `qed_fast_path_inactive` | gauge | `setting`, `reason`: 1 for each configured fast path setting that the worker's own pins keep from every run. `verifier_mismatch` (`QED_COMPARATOR_DERIVE_CANARY` is not `QED_VERIFY_IMAGE`), `library_not_admitted` (the `QED_SHARED_MODULE_REPLAY` scope names a library that `QED_ENVIRONMENT_IMAGES` does not), `replay_selector_inactive` and `comparator_derive_inactive` (a setting that depends on one of those). Set at start; no series means none (ADR 0047) |
| `qed_slot_ready` | gauge | `role`, `pool`: ready slots of each pool (verification.md, "Slots") |
| `qed_slot_refill_seconds` | histogram | `role`: from a slot pod's create to its role finishing preparation |
| `qed_slot_attach_round_trip_seconds` | histogram | `role`: from the attach to a leased slot to its result frame, the command's run included |
| `qed_slot_exit_to_watch_seconds` | histogram | `role`: from a slot's result frame to the worker seeing its container's exit |
| `qed_slot_leases_total` | counter | `role`, `outcome`: `served`, `none_ready` (no ready slot; the step ran as a Job), `too_large` (inputs over `QED_SLOT_INPUT_MIB`), `busy` (no share of the worker's slot input bytes within 10 s), `fault`, `budget` (the command reached a slot's limit and ran again as a Job), `not_zero` (the command did not exit 0; the step ran as a Job) or `claim_lost` |
| `qed_slot_faults_total` | counter | `role`, `why`: where a slot failed, for example `attach`, `answer` (frames that do not check out), `exit` (the exit the watch saw is not the answer's), `watch`, `lease` or `refill` (a slot pod that did not start). Each faulted step ran again as a Job |
| `qed_slot_step_paths_total` | counter | `path`: `slot` or `job`, for steps that had a slot plan while slots are on. Each step's record says which path served it |

`qed_kubernetes_phase_seconds` observes each measured phase of each attempt once, including
attempts that were retried. Like `qed_step_seconds`, its verdict label is the initially
announced step verdict. Later amendments update the stored step without recording another
observation. The sealed step contains the final verdict and timings. Its fixed phase labels are `attempt`, `volume`, `memory_wait`,
`path_wait`, `stage_in`, `placement_wait`, `job`, `api_wait`, `container_wall` and `stage_out`.
Absent measurements produce no sample. The three Job-related intervals overlap; compare their
distributions separately. The full ordered measurements are in the step's sealed outputs
([verification](verification.md#kubernetes-production)).

Queue metrics cover cost classes with a positive `QED_CLASSES` slot count. The oldest queued
job's age starts when it becomes eligible to run. The age is zero when no jobs are ready.
The worker refreshes queue and log metrics every 30 seconds. The snapshot timestamp is the
start of the last successful refresh. A failed refresh leaves that timestamp in place.
The signed head timestamp is zero before the first head is signed. The oldest unsigned entry
timestamp is zero when the latest signed head covers the entire log or the log is empty.

Alerts to add in `stubbi/cloud`: no head signed for two intervals; `qed_jobs{state="queued"}`
growing for an hour with no `qed_runs_total` increase; a run share of `fault` above 20 % over an
hour; `verify-log` failing (run it as a CronJob); a job that waited for room for 30 minutes in all
(`max_over_time(qed_jobs_waiting_for_room_longest_seconds[15m]) > 1800`);
`QedVerificationRoomHeldOutsideQed`, a room of zero with no QED verify job running and verify jobs
queued, for 15 minutes (`max(qed_verify_room_held_outside_qed) == 1 and on()
sum(qed_jobs{kind="verify", state="queued"}) > 0`, gated on a room read within the last minute as
well), which is the only bound on such a wait: no job ends for it; a job that ended after waiting for room (`increase(qed_room_waits_total{outcome="ended"}[1h]) >
0`: it records no run, so `qed_runs_total` does not see it); claims left behind for 15 minutes
(`qed_verify_left_behind{resource="persistentvolumeclaims"} > 0`), which the reaper removes within
a minute unless something holds them; the quotas unread for 15 minutes (`time() -
qed_verify_room_read_timestamp_seconds > 900`); a side loop or the signing pass that panicked
within the hour (`increase(qed_worker_task_panics_total{task!~"job|loop"}[1h]) > 0`), which
`/healthz` does not show as unhealthy. Gate the queue-based ones on a fresh snapshot
(`qed_queue_snapshot_unixtime_seconds > time() - 180`). The room gauges are set every ten seconds;
the waiting gauges with the queue metrics.
Warn when the step memory table is too small, `QedStepMemoryTooSmall`: for one environment and
role, at least three sized steps ran once more within an hour and they are more than 5 % of the
sized steps (`sum by (environment, role) (increase_pure(qed_step_memory_retries_total[1h])) >= 3
and sum by (environment, role) (increase_pure(qed_step_memory_retries_total[1h])) / sum by
(environment, role) (increase_pure(qed_step_memory_sized_total[1h])) > 0.05`). A retry costs the
check the time of one more step, never its verdict; a proof can make its own build need more, so
one retry alone does not warn. Raise the role's entry in `QED_STEP_MEMORY_BY_ENVIRONMENT`, or set
it to `off`, and measure again with the Step memory workflow. The worker exposes each environment
and role of the table at zero from start-up.
Also alert when `qed_module_reuse_total{outcome="refused"}` or `{outcome="error"}` increases,
which means records that runs could not use or a registry they could not read. Warn when
`max by (setting, reason) (qed_fast_path_inactive) > 0` for 15 minutes: a pin moved without the
setting that names it, and the runs it was meant for take the ordinary path. Speed is lost and no
check changes, so it warns and does not page. stubbi/cloud's CI already fails a verifier hand-off
while `QED_COMPARATOR_DERIVE_CANARY` names another verifier, so this alert covers what reaches
production anyway (ADR 0047).
For slots, the slot metrics take the place of `QedVerificationPodPending`: a slot waits in
`Running`, and the worker deletes one that has not signalled readiness within `QED_SLOT_PENDING_SECS` (120 s). Warn when a pool runs dry
while steps ask (`qed_slot_ready == 0` while `increase(qed_slot_leases_total{outcome="none_ready"}[15m]) > 0`
for 15 minutes) or when `qed_slot_faults_total` rises by more than 5 in 15 minutes. Neither costs
a verdict: each such step runs as a Job.
Alert when requests to the staging bucket keep failing, `QedVerificationStagingFailing`: two or
more in 15 minutes, for 5 minutes
(`sum(increase_pure(qed_verify_staging_failures_total{job="qed", service="qed-worker", cause="storage"}[15m])) >= 2`).
Each such copy faults a step and its run is queued again; the alerts on faulted runs fire only
once many runs have faulted. On 13 Dec 2026 the object store answered 503 for about three minutes
and two copies failed. The alert counts `storage` alone, because a submitted file can cause the
other causes: a proof that leaves a name that is not UTF-8 adds one `outputs` count per attempt.

Logs are JSON lines from `tracing`. OpenTelemetry traces are not wired yet.

### Public package byte reads

The web process may retain checked immutable public allocation bytes. It uses
one exact key: scope, store, allocation generation, provider version, SHA-256
and byte length. It never caches admission or authorization. Each request
checks the current signed public admission and exact selected allocation before
and after reading, including a cache hit or a wait for another read. It
rechecks length and SHA-256 on each hit. Public responses remain `Cache-Control:
no-store`.

The per-process cache retains at most 8 MiB of payload and 128 entries. An
object above 1 MiB bypasses the cache. Entries expire 60 seconds after insertion
using a monotonic clock, with no renewal on reads. A cacheable miss may share
one provider read with other requests for the same exact version. At most eight
keys may have live read locks. Wait and provider read together have the existing
30-second limit. Cancellation releases the lock without a detached read.
The eight existing download slots remain held through response body lifetime;
bytes evicted while a response holds them count against those slots. The
additional resident cache budget is separate from the existing 8 × 16 MiB
request payload bound. Metadata and provider streaming overhead are separate.

The current QED public admission is the authority for delivery. Withdrawing a
storage ACL alone does not revoke an already checked resident value while QED's
signed admission is still current. Withdraw the QED source entitlement or
selection first if the public response must stop immediately. Old cache entries
cannot grant delivery, and no expired entry is used. The web process does not
fall back to a writer credential for registry bytes.

Metrics have no package, digest or owner labels. `qed_registry_byte_reads_total`
labels `treatment` as `hit`, `load` or `bypass`; a load or bypass counts a
provider read attempt, and a hit counts checked resident bytes. All treatments
precede the request's final entitlement check and cannot be interpreted as
successful deliveries. The gauges `qed_registry_byte_cache_entries`,
`qed_registry_byte_cache_resident_bytes` and
`qed_registry_byte_cache_flight_keys` show current cache pressure.


## Health

`/healthz` answers 200 while the worker's housekeeping makes progress, and 503 when its last step
is more than five minutes old or a loop the worker cannot do without has panicked. Housekeeping
stamps each step: releasing expired leases, queueing sweeps, reaping and cleaning the work root.
It runs every 15 seconds, and each step gives up after a minute and is tried again, so a database
or API server that does not answer does not make the worker unhealthy by itself. Signing the log
head runs in a task of its own, one pass at a time, and is never cut short; a pass that panics
shows under `loop_panics` as `signing` and is tried again when due. Verification steps
stamp nothing here, so however long one runs it never fails the probe. The body is JSON:
`status`, `why` when unhealthy, `housekeeping_secs_ago`, `started_at`, `loop_panics` (each side
loop that panicked: how often, what it said last, when), and for `qed-worker serve` the `worker`,
its `start_reason` and `starts_on_this_volume`.

Both probes start before the database connection and the environments. During start-up only
`/healthz` answers 200, for up to five minutes.

Use `/readyz` for readiness. It answers 503 until a job loop successfully polls the queue.
On Kubernetes the worker must first read the quotas successfully. Until then it takes only work
other than verification, even after a timeout. A response with no applicable quota counts as a
successful read. An empty queue and a full cluster both count as a successful poll.
A worker with no enabled classes stays unready. A failed poll takes readiness down until
the next successful poll. The probe also answers 503 whenever liveness fails and from the start
of shutdown, even if a poll finishes while jobs drain. Keep `/healthz` as the liveness probe.

For a rolling release, first pin an image that serves `/readyz` on the worker's HTTP port.
Then switch the readiness probe and allow the two workers to overlap. An older image answers
404 and would stall the rollout.

The verifier image can change between steps during a release. If the Job controller reports
that the sandbox policy now requires a different pinned verifier digest for this worker's
Job, the run returns to the queue without using an attempt, under the same backoff and
`QED_ROOM_WAIT_SECS` limit as a quota wait. This worker pauses verification claims for
60 seconds and reports unready on its next poll until a successful poll after the pause.
Other jobs and liveness continue. No worker takes an image from an event. A different
admission denial remains a fault.

A job whose task panics is recorded as failed with "the worker panicked while running the job: …"
and uses its attempt; its lease ends with it. A loop the worker cannot do without that panics
(housekeeping, a job loop, the room loop) stops the worker the way SIGTERM
does, and the process exits with status 1 for the kubelet to start it again. A side loop that
panics (metrics, registry publication and retry, trust services) starts again after 10 seconds,
doubling to 10 minutes while it keeps panicking; the worker stays healthy and goes on verifying.

`qed-worker serve` keeps `.qed-worker.json` in `QED_WORK_ROOT`, a volume that outlives a restart
of the container but not the pod. At each start it reads why the last worker on the volume ended,
and logs "worker started" with the reason, the earlier worker's id, start and last sign of life.
The reasons, the label of `qed_worker_starts_total`:

| Reason | Meaning |
| --- | --- |
| `first` | No earlier worker on this volume: a new pod (a release, an eviction, a preemption, a node that went away) |
| `killed` | The earlier worker ended without shutting down: the out-of-memory killer, SIGKILL after the grace period, a crash |
| `signal` | The earlier worker stopped on SIGTERM or SIGINT and the container started again in the same pod, most often after a failed liveness probe |
| `loop_failed` | The earlier worker stopped because one of its loops panicked |
| `error` | The earlier worker stopped on an error, at start-up or after |
| `unknown` | The file could not be read |

Every minute housekeeping also removes from the work root what was last changed before this
worker started: the directories of runs that are no longer running, and staged archives under
`.qed-staging`. A worker that was killed leaves them, and a volume that fills gets the pod
evicted. The directories of runs still running stay until their runs end. A removal that takes
more than a minute goes on in its thread, and the passes after it skip the work root until it
has ended. Once such a removal has run for more than ten minutes, housekeeping logs a warning
with its age in `seconds` every minute until it ends. At shutdown the worker removes the
directories of the jobs it put back. While a removal that housekeeping started still runs, the
shutdown skips this and logs a warning.

## Memory

What the worker process holds, from the code, with production's `QED_CLASSES` (`S=1,M=6,L=1`):

- The reference constants of each loaded environment, for the whole process.
- Per running step, the first 4 MiB and the last 1 MiB of its log.
- One export read at a time (`EXPORT_READS`): an export kept in the blob store, read whole into
  memory, up to `QED_KEEP_EXPORTS_UP_TO`; a project's or a library's exports; and, when
  `QED_DEPENDENCY_TRIAL` or `QED_DEPENDENCY_BASE_CAPTURE` runs, the pair's exports they read.
- Per run that copies files in, one multipart upload to the staging bucket: up to four 16 MiB
  parts in flight and an 8 MiB read buffer. Copies back stream to files.
- Each compiled module stored for reuse, read whole, one at a time.

A pair's analysis parses both of its exports at once, 229 MiB at peak for the Formal Conjectures
pair's 70 and 83 MB exports, and the files its export kernels check take one more parse of the
solution's export. With `QED_ANALYSIS=child` this runs in `qed-worker analyze`, a child process of
the worker's binary, up to `QED_ANALYSES_AT_ONCE` at a time, each with `QED_ANALYSIS_MEMORY_MIB`
of address space. A pair whose parse needs more faults with a reason that names the limit. What a
child used goes back to the system when it exits. The children count against the worker
container's memory limit. On cgroup v2, Kubernetes 1.28 and later set `memory.oom.group`, so the
kernel ends every process of a container that runs out of memory, the worker too; a child's
`oom_score_adj` of 1000 only matters where it picks one process. What keeps a child from taking the
worker with it is its address space: `QED_ANALYSES_AT_ONCE` times `QED_ANALYSIS_MEMORY_MIB`, plus
the worker's own resident size and a kept export, must fit in the limit. In stubbi/cloud's
2048Mi, one child of 1 GiB leaves the worker 1 GiB.

glibc keeps memory freed by one thread in that thread's arena for reuse, and the worker has a
runtime thread per core, so the resident size grows past what is in use. With the analysis in the
worker, the worker restarted every 15 to 35 minutes on 19 December 2026. stubbi/cloud sets
`MALLOC_ARENA_MAX=2`. `qed_worker_resident_memory_bytes{at="peak"}` near the container's memory
limit, and starts with reason `killed`, mean the limit is too low.

## Runbook

- **The log does not verify.** `qed-worker verify-log` names the first broken entry or the stored
  attestation that no longer matches. Stop the worker, keep the database as it is, and compare with
  the public mirror and the heads in Rekor. Do not repair rows by hand.
- **Jobs stuck in `running`.** Housekeeping releases expired leases every 15 seconds and marks the runs
  they left behind abandoned. A job stuck longer than its lease means no worker is running
  housekeeping. A run renews its job's lease until its record is written and stops on every way
  out, a panic included, so a job held `running` by a live worker is a run that is still going.
- **The worker restarts.** The worker logs "worker started" with the reason, and
  `qed_worker_starts_total` counts the starts of a pod by reason (see "Health"). `killed` with
  `qed_worker_resident_memory_bytes{at="peak"}` near the limit is the out-of-memory killer: check
  `kubectl -n qed get pod -l app.kubernetes.io/name=qed-worker -o
  jsonpath='{..lastState}'` for `OOMKilled` and raise the worker's memory. `signal` is most often
  a failed liveness probe (`kubectl -n qed get events`): `/healthz` says why, and
  `qed_worker_loop_progress_timestamp_seconds{loop="housekeeping"}` when housekeeping last passed.
  `loop_failed` names the loop and what it said in the log line before the stop. A new pod each
  time (`first`) is an eviction, a preemption or a release.
- **A release or restart and its runs.** With `QED_ADOPT_SECS` above 0, the runs a stopping
  worker held are `suspended` and keep their step Jobs and volumes (ADR 0053):
  `kubectl -n qed-verify get jobs -l qed.so/run=<run>` lists them, with their identity in the
  `qed.so/identity` annotation. The next worker follows a Job only when the identity it computes
  from the Job's own spec equals that annotation, so a Job changed by hand is deleted and its step
  runs again. The next claim of the job takes the run up;
  `qed_runs_taken_up_total` says how many went on, and `qed_step_attempts_adopted_total` how many
  attempts it did not run again. A run taken up starts its steps from the first, so its run page
  starts again too. Runs that are still `suspended` after `QED_ADOPT_SECS` are abandoned by
  housekeeping, and the reaper removes their Jobs and volumes. A release that moves
  `QED_VERIFY_IMAGE` changes every step Job's identity: its runs are taken up, but each step runs
  again.

  Only a release that moves the worker's or the verifier's pin in stubbi/cloud restarts the worker
  (with the signer and the migration Job, which run the worker image). The worker's pin moves only
  when one of `WORKER_PATHS` in `.github/workflows/images.yaml` changed since the commit of the
  pinned worker: a crate the worker or its bundled `qed-verify` builds with, any workspace
  manifest or the lock file, `migrations/`, `deploy/worker/`, the environment files the crates
  compile in, `.dockerignore` or `scripts/build-image.sh`. The verifier's pin moves only when one
  of `VERIFY_PATHS` changed since the pinned verifier's commit. A release that changes only the
  site, documentation, CI or other scripts moves neither, and pins only `qed-web`. A migration
  always moves the worker, so the Job that applies it runs before the site waits for it. A new
  verifier pin also restarts the worker, since the worker names that image (`QED_VERIFY_IMAGE`).
  The Images workflow chooses what to build (`scripts/release-images.sh`); stubbi/cloud's QED
  release hand-off decides against what it has pinned, keeps a pin whose inputs did not change
  even when the release built a new image, and refuses a release that leaves out an image whose
  inputs changed. `docs/deployment.md`, "Worker inputs", has the reasons.
- **Jobs interrupted again and again.** `jobs.interruptions` counts the runs of a job cut off
  because its worker stopped: told to (a deploy) or killed, when the lease ran out. The first 20
  lease expiries of a job use no attempt; after that each uses one, and the job ends `failed` with
  `last_error` `the worker stopped renewing its lease`. Many jobs with interruptions point at
  worker restarts (`kubectl -n qed get pods`: restarts and the last state's reason, such as
  `OOMKilled`); one job far ahead of the others may itself be what kills its worker.
- **No run ends.** `GET /api/v1/status` counts runs of every visibility (`runs`), the queued verify
  jobs by readiness and cost class (`queue.verify`) and the worker starts (`worker_starts`). Jobs
  ready for over two hours with no run ending in two hours fail the Production check. While batch
  work is parked on purpose (`PARKED_BATCH: 'on'` in `production-check.yaml`), it judges only the
  verify jobs a person waits for (`queue.verify.interactive`), after one hour. Any run that ends in
  that hour, also a check of a submitted export, hides a stall of the others, and a draft the sweep
  queues again after a fault is batch work, which waits and is not judged. A run that
  faults counts as ended, so a worker whose every run faults does not look stalled here;
  QedVerificationFaultsRising in stubbi/cloud covers that. Many `abandoned` runs with several
  worker starts mean the worker restarts before its runs end: each restart abandons the runs under
  way and counts an interruption of their jobs. The Production check does not judge worker
  starts, since a release that moves the worker or the verifier starts a new worker; QedWorkerRestarting in stubbi/cloud reads the
  restart counter of each worker pod and leaves rollouts out. Look at the worker pod's restarts
  and its last state (`OOMKilled`, a failed liveness probe) and at its log before the restart.
  Ready jobs of one class with an old `oldest_ready_since` while others run point at that class:
  parked in `QED_CLASSES`, or without room in the cluster.
- **Library replays, after ADR 0058.** QED no longer replays library images. A run on the image
  of `v4.33.1-fc-9097e2f9` counts its kernels on the library taken as given, and its record says so
  (`environment.library`). `library_replays` in `GET /api/v1/status` keeps the record of the replay
  that ran before (ADR 0048), with each image's `basis`; nothing in it changes now. Verify jobs a
  worker of an earlier release held for a replay are let go when a worker starts: the log says
  `verify jobs held for a library replay are due` with their count, and `queue.verify.held` and
  `held_jobs` read 0 afterwards. If the database could not be reached then, each held job is due
  when its hold runs out, six hours at most after it was held. A worker that still has a
  `QED_LIBRARY_REPLAY` setting logs a warning naming it. The gauges
  `qed_library_replay_roots{environment,state}`, `qed_library_replay_set{environment}`,
  `qed_library_replay_stuck{environment,root}` and `qed_library_replay_pending_seconds{environment}`
  are gone, and so is the log warning for a replay plan that is `stalled`. stubbi/cloud#499
  removed every alert and rule that read them (`QedLibraryReplayMissing` and the other replay
  alerts, and the rules `qed_library_replay_expected` and `qed_library_replay_pending`) and the
  three settings, before the pin of this release; no alert fires when the gauges go. The worker
  running before it is safe without the settings: it names the sealed set in a run from the
  library images it mounts (`library_identities`), not from `QED_LIBRARY_REPLAY`, and its replay
  is sealed. Once for each library image QED takes as given, a sweep queues one more run of each
  public candidate whose latest run there passed but was recorded without a basis for the library
  (`sweep` job, reason `library-given`, which names the image's digest); the worker logs `sweep`
  with `enqueued`. It reads candidates 500 at a time. A change that swaps the digest `GIVEN` names
  for an environment queues every public run that passed there on the old image once more.
- **Jobs waiting for room.** A batch item `queued` with `waiting_for_room_since` and a candidate
  reason `waiting for room in QED's cluster: …` names what the cluster refused. Check
  `qed_verify_left_behind` and `kubectl -n qed-verify get pvc,jobs,pods`: a claim or pod that stays
  after its run ended (a finalizer, a pod that does not go) holds a place until it is gone. A pod
  that no node has room for needs the QED Lean pool to grow. Waiting uses no attempt; a refused job
  ends when its next backoff would exhaust `QED_ROOM_WAIT_SECS` of refused time.
  `qed_verify_run_slots` at 0 holds back every
  verify job, and none of them ever ends for it:
  `qed_verify_run_slots_by_resource` says which resource has no room, and `qed_verify_left_behind`
  what holds it. With nothing left behind, a run needs more than a quota allows; the worker logs
  the resource when that starts, and the held-back jobs' reason names it.
- **`QedVerificationRoomHeldOutsideQed`.** The quotas of `qed-verify` leave room for no run, no QED
  verify job runs, and verify jobs are queued. They wait until the room is freed. Check, in order:
  volumes left behind (`qed_verify_left_behind{resource="persistentvolumeclaims"}`,
  `kubectl -n qed-verify get pvc`: a claim of a run that ended, held by a finalizer or a pod that
  does not go); pods of other kinds in `qed-verify` (`kubectl -n qed-verify get pods`, and
  `qed_verify_left_behind` for pods, memory and CPU); the quota itself (`kubectl -n qed-verify
  describe resourcequota`), which may be smaller than one run, as the worker's log says.
- **Many faults.** Look at the reason of the first faulted step. "out of memory: the step used all
  of the N MiB it may use" is the out-of-memory killer at the step's limit (`outputs`:
  `out_of_memory_limit_bytes`). A step that asked for its measured need, below `QED_STEP_MEMORY`,
  has already run once more with `QED_STEP_MEMORY` (`earlier_attempt_out_of_memory_bytes`).
  In the 10Gi step and 20Gi run configuration, a new attempt of an ordinary
  v4.33.1-fc-9097e2f9 pair after a solution build memory fault requests 16Gi
  for its unsized builds. The run still shares 20Gi. Replay and export keep
  their limits. No writable step runs twice in the same directory.
  Where that keeps happening, set
  `QED_STEP_MEMORY_MIN` to `QED_STEP_MEMORY`. Where a step at `QED_STEP_MEMORY` runs out, raise
  `QED_STEP_MEMORY` toward the namespace's LimitRange, and `QED_RUN_MEMORY` with it. A time limit
  means the class is wrong for the job. A reason that ends with "128 is the container runtime's
  internal error code, …" is that of a step that ran again after an end with exit code 128 or a
  memory kill, and then ended with 128. runsc 20261012.0 reports a memory kill so under the systemd
  cgroup driver, and the runtime gives 128 to failures of its own too. The step's
  `kubernetes_timing` lists each attempt's limit and exit code.
- **Refused inputs.** A fault whose step has the output `refusal_policy` is a refusal: QED's input
  policy decided it from the inputs alone, and the same inputs under the same verifier are refused
  again (docs/verification.md, "Refusals"). Its job ends at its first attempt, and the fault sweep
  leaves its candidate out until the verifier changes, which every release with a new verify image
  does. Projects that pin ProofWidgets are refused at `fetch:dependencies` for
  `widget/package-lock.json.trace`. A refusal is no outage, and needs a change to the policy, to the
  environments or to the project. The refusals under the input policy:

  ```sql
  select r.verifier, count(*), max(r.recorded_at) from input_refusals r
  join candidates c on c.id = r.candidate_id and c.input_generation = r.input_generation
  where c.state = 'fault' group by r.verifier;
  ```

  A change that only routes candidates to another environment (`Environments::choose`) is no new
  verifier. To run the candidates it fixes before the next verify image, delete their rows from
  `input_refusals`. The next fault sweep runs them once.

  A capture the capture policy refused ends `refused` in `registry_package_capture_retries`, and
  `qed_registry_capture_outcomes_total{outcome="refused"}` counts it. The proof's pass stands, and
  no recapture follows. A release that changes the capture policy is a new build profile, but
  nothing queues a run under it: the candidate passed, so the fault sweep leaves it alone, and only
  the daily sample or an environment sweep would run it. To capture under the new profile now,
  queue one verify job for the candidate. Its run captures as any run of a selected source does:

  ```sql
  insert into jobs (kind, payload, priority, idempotency_key, max_attempts, cost_class)
  select 'verify', jsonb_build_object('candidate', id::text, 'input_generation', input_generation),
         150, 'verify:' || id || ':recapture:' || to_char(now(), 'YYYYMMDDHH24MI'), 1,
         case when cost_class in ('S', 'L', 'XL') then cost_class else 'M' end
  from candidates where id = '<candidate>';
  ```
- **`QedVerificationStagingFailing`.** Copies of step files to or from the run volumes fail, and
  each faults its step: "the step ran, but its outputs could not be copied back: …" or "the step's inputs could
  not be copied to its volume: …". The alert counts `cause="storage"` of
  `qed_verify_staging_failures_total`: a request to the staging bucket (`QED_STAGING_BUCKET`, by
  default the artifacts bucket) failed, the worker's own or the `collect` Job's. Check the object
  store's status, and the step's reason for the status code the request got. The other causes do
  not alert: `outputs` and `volume` can come from what a submitted file leaves, `collector` is a
  `collect` Job that did not start or finish, and `other` an archive that did not check out or the
  worker's disk. The worker queues each faulted job again with backoff until its attempts run out.
- **Rotating the log key.** `qed-worker keygen`, store the seed in 1Password, deploy. The worker
  publishes the new key when it first signs; old heads keep their key id and stay verifiable.

## Local development

```
scripts/dev-db.sh                                   # or any Postgres; tests use DATABASE_URL
export DATABASE_URL=postgres://qed@127.0.0.1:5433/qed
qed-worker migrate
qed-worker submit-project --source-id submissions --repo … --commit … --environment … --cost-class M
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

### Check step Jobs with runsc

Use a disposable Linux x86-64 VM with root access, Docker, Rust and the runsc binary being
qualified. Set `verify_image` to the public verifier image by digest. For a private registry,
authenticate Docker before pulling. Run these commands as root from the QED checkout. The VM's
`/opt` must be available as a mount point. This gives the test controller the same measured
profiles, tools and reference files as the steps.

```sh
set -eu
scratch=$(mktemp -d)
mkdir -m 0755 "$scratch/rootfs"
container=$(docker create --platform linux/amd64 "$verify_image")
docker export --output "$scratch/verify.tar" "$container"
docker rm "$container"
tar -xf "$scratch/verify.tar" -C "$scratch/rootfs"
mount --bind "$scratch/rootfs/opt" /opt
mount -o remount,bind,ro /opt

export QED_FAKE_CLUSTER_RUNSC=/absolute/path/to/runsc
export QED_FAKE_CLUSTER_ROOTFS="$scratch/rootfs"
"$QED_FAKE_CLUSTER_RUNSC" --version
for version in 4.33.1 4.36.0; do
  QED_TEST_ENV="/opt/qed/environments/env-v${version}-core.json" \
    cargo test --locked -p qed-worker --lib kube:: -- --nocapture
done
```

Each step gets a separate runsc sandbox using its pod's command, user, working directory and
volume mounts. `collect` runs in the test process against in-memory staging. The harness
uses loopback only, including for fetch steps. Kubelet, admission, Cilium, pod resource limits
and the OCI seccomp profile remain outside this test.

## Standalone verification for all accounts

Set QED_FC_ACCESS to one of the two modes below on web and worker with QED_EXPORT_CHECKS
set only to `v4.33.1-fc-9097e2f9`. Unset QED_FC_QUALIFICATION_OWNERS on both.
Pin the reproduced name table and the reviewed verifier. The worker needs
the FC slot environment, QED_FC_WARM_IMPORTS set to exactly the mode's lists,
and one check at a time (QED_EXPORT_CHECK_RUNS=1). Removing the settings from
both deployments disables the service. Remove them before reverting images.

| Mode | Imports | `QED_FC_WARM_IMPORTS` | Export | New declarations | Source |
|---|---|---|---|---|---|
| `accounts-init-v1` | only `Init` | `["Init"]` | 128 KiB | 1 to 16 | 64 KiB |
| `accounts-library-v1` | only `Init`, or `Init` and `Mathlib` | `[["Init"],["Init","Mathlib"]]` | 8 MiB | 1 to 2,048 | 256 KiB |

Set `accounts-library-v1` only after QED's owner approved it (ADR 0056). A slot
that imported Mathlib holds about 0.65 GiB once ready, so 1Gi is a fair request.
Set `QED_SLOT_LIBRARY_MEMORY`, its limit, to 4Gi: the worker refuses to start with
less. The first slot on a node reads
the library from disk, and about 3.4 GiB of page cache is charged to it: at 1Gi
and 2Gi such slots were killed or too slow to use. A few proofs also need more
than 2 GiB (measured 25 December 2026 on GitHub runners, branch
`bench/warm-mathlib`). A slot over its limit gives no verdict. Slots with `Init`
keep `QED_SLOT_MEMORY`; no large export that imports only `Init` was measured.

For 28 Mathlib proofs within the 8 MiB the slower kernel answered in 1.3 s at the
median, and 22 took under 3 s. Two reached the 30 s limit, which gives no pass.
Size does not predict it: one of the two was 0.6 MB. QED's reader also refuses a
module whose declarations share so much that its entries pass 64 MiB together.

Change to the wider mode on the worker first, and on web once no older worker
runs. Change back on web first. A worker in the narrower mode refuses what a web
process in the wider one accepted. The worker takes one check at a time, so a
check that waits up to 45 seconds for its pair holds the checks behind it.

Accept REST, CLI and MCP for every authenticated account under existing
environment grants. One web process admits at most six new direct checks a
minute per account, twelve in total, and twelve direct uploads per account.
HTTP uploads need Content-Length. Each request must name a namespace of
its own account. The table gives the largest export and source. Only
standalone modules with exactly the mode's library imports are supported: a
narrower import such as `Mathlib.Tactic` is refused. Each request gets a fresh
private verdict about the export. Registry entries and public listings are
outside this operation. A worker waits up to 45 seconds for two warm
slots: on 26 December 2026 a slot with Mathlib took about 28 seconds to replace
in production, so of several checks sent at once the later ones wait for theirs.
A miss or fault gives no pass. Retry later or submit source.

In these modes the worker keeps the two pools of each import list warm from its
start: two ready slots each, whatever `QED_SLOT_IDLE_SECS` says. New slots go to
these pools first, and to the one that has fewest. A waiting check counts once
at most, however often it looks. Slots are replaced before
`QED_SLOT_MAX_AGE_SECS` retires them: beside the old ones while
`QED_SLOT_MAX` and the quota leave room, and otherwise one at a time, which
leaves each pool at least one ready slot. That takes a `QED_SLOT_MAX` of four
or more for each import list: with less, a pool is empty while its only slot is
replaced. `accounts-library-v1` refuses to start below 8, and needs more than 8
if other environments use slots. Slots of other pools that fail to start do not hold these back. When runs need the
room, ready slots of other pools go first, then these.

The four slots of one import list request 2 CPU and 4Gi at the defaults for as long as the worker
runs. On a node of 22 GiB one 10 GiB step fits beside them, not two. That holds
for both lists too, which request 8Gi. The limits of the Mathlib slots add up to
more than such a node has left, and a node short of memory ends slots, over their
request, before steps. The cluster autoscaler
removes no node that holds a slot, since a slot is a bare pod. So every slot
prefers the node with the most slots. While that node has room, those elsewhere
move there as they are replaced, and a node that a burst of work started can go
again.
