# 0025: Verification at registry scale

Status: proposed, 7 Dec 2026. Builds on ADR 0018 (warm capacity), ADR 0021 (library environments
replay the run's modules), ADR 0023 (module records reused by pair runs, branch
`feat/reusable-modules`, #168) and ADR 0024 (a run's steps as a graph, branch `perf/parallel-steps`,
#169). Sets targets for the time and cost of a verification, and the order of the work that
follows #167, #168 and #169.

## Context

Clients now send QED their checks instead of running Lean in their own CI. The first one sends the
pairs of its pull requests in verification batches (ADR 0017), and needs each answer sooner than
its CI gives one. QED has to plan for many such clients, and for people and agents who submit
single files.

**Today.** In production on 7 Dec 2026, 13 finished pairs of a 92-pair batch in
`v4.33.1-fc-9097e2f9` took a median of 35.6 minutes (ADR 0024, Context). The client's CI took 120
to 134 s for the same pull requests. #164 changed the two counted kernels, which took 580 s and
568 s of a pair; ADR 0022 measured seconds per module under runsc on a VM, and production has not
been measured since. ADR 0024 models a whole pair at 552 s with one step at a time, 266 s as a
graph, and about 142 s after its follow-ups.

Five steps of a pair, medians of that batch (ADR 0024):

| Step | Production | Native, 2 vCPU |
| --- | --- | --- |
| `build:challenge`, one module | 102 s | 29 s |
| `export:challenge` | 130 s | 18 s |
| `build:solution` | 112 s | 18 s |
| `check:modules` | 55 s | 0.2 s |
| `export:solution` | 88 s | 8 s |
| **Sum** | **487 s** | **73 s** |

About 85% of the production time of these steps is spent outside the commands' own work. What is
known about it:

- **Pods.** Each command step is up to three Jobs: a copy in, the step, a copy back. A pod starts in
  4 to 7 s, or 19 to 32 s when the run's volume moves to another node (ADR 0024). #165 mostly
  prevents the move. `check:modules` loads no library; its 55 s is pods and copies.
- **The library.** The four other steps start a Lean process that imports the Formal Conjectures
  closure, about 5 GB of compiled modules. Natively, `qed-export` of one module took 155 s with a
  cold page cache, where the batch's native median for that step was 18 s.
- **gVisor.** #163 measured one `build:challenge` at 56 to 64 s in the cluster against 18 to 23 s
  outside it, about three times native. ADR 0024's model takes 1.5 times.

How these split inside a production step is not recorded. Under the Kubernetes executor a step's
record has its wall time, which includes the wait for its pod (`crates/qed-worker/src/kube/cluster.rs`,
`outcome_of`), and leaves CPU time and peak memory at zero.

**Capacity.** The QED Lean pool autoscales from one to four cpx52 nodes, at most 48 vCPU and
4 × 22.3 GiB. The `qed-verify` quota holds 16 pods, 24 CPU and 80 GiB. Since stubbi/cloud#294
the worker runs up to eight runs, and each step requests 10 GiB. Beside the warm DaemonSets' pods,
the memory quota holds seven such steps (ADR 0024). The v4.36 export kernels peaked at 156 to
369 MiB natively on a 96 MB export. With ADR 0024's settings (six steps of a run at once), the
16-pod quota holds one run, and 26 pods would hold three.

**A model for planning.** Take 100 million accounts, and 1% of them submitting one proof a day:
1 million proofs a day, 11.6 a second on average. Plan for ten times that at peak, 116 a second. At
552 s of one reserved CPU a proof, the average alone needs about 6,400 CPUs. At 30 CPU seconds a
proof it needs about 350, and 3,500 at peak. The cost of a proof has to come down by an order of
magnitude before more nodes make sense. These numbers are assumptions to plan with. The budgets
below are what QED measures.

## Decision

### 1. Each step records where its time went

The executor records, for every step, the time until its pod ran, the time of each copy, and the
command's own wall time. It reads them from the pod's status and its own clock, and they go into
the step's record in the attestation. This changes `kube/cluster.rs`, which #167 and #169 also
change, so it follows them.

A step's CPU time and peak memory come from the cluster's container metrics, which VictoriaMetrics
already scrapes, joined by the pod's name. They never come from the step. A stats file the
measuring shim (`qed-verify measure`) wrote inside the pod would be the step's own claim, since the
step can create the file first. The worker exports the wait for a log entry (decision 5) as a
metric of its own, since it happens after the attestation is sealed.

A scheduled production check then reads the last day's attestations and metrics and reports these
budgets, first as reports and as failures once a week of runs meets them:

| Request | Budget |
| --- | --- |
| A request answered from an earlier run (decision 3) | under 1 s |
| A pair in a library environment | p50 under 120 s and p95 under 240 s from submission to sealed result |
| A standalone file that imports the library | p50 under 60 s |
| A step's time outside its command | under 10% of the step |

In ADR 0024's graph the native critical path of a pair is about 96 s, so the pair's p50 leaves
about 24 s for everything outside the commands. A standalone file's native work is about 46 s:
build 18 s, export 8 s and kernels about 20 s. The CPU budget of a pair follows its first
measurement. The five steps above took 73 s natively, and the advisory export kernels about 70 s
more. A pair cannot cost less than that without reuse (decision 3).

### 2. Measure the library's reads before changing the nodes

Decision 1 shows whether a step waits for reads: its wall time far above its CPU time. If build
and export steps do, the next change keeps each admitted library in the Lean nodes' page cache.
Two facts bound that change. Page cache is charged to the memory cgroup of the process that reads
it. So `qed-library-warm` at its 64Mi limit keeps about 64 MiB cached. A limit large enough for
5 GB counts against the `qed-verify` quota, which the steps fill. On the other hand, pages a
finished step read may stay cached on the node after its pod ends. Then the change would only
help on a new node. The measurement decides between these. The runsc settings #163 listed for
the library's image volume (directfs, `overlay2`, file access mode for mounts) are measured in the
same window, one at a time.

### 3. A result is reused by its run key

ADR 0023 reuses compiled challenge modules. This decision reuses whole results.

1. **The run key.** The SHA-256 of the RFC 8785 canonical JSON of:
   - the spec the run checked (`spec.json`, `crates/qed-verify/src/spec.rs`) without its
     provenance fields (`source`, `external_id`, `origin`). Each source file keeps its module and
     its place in the list, and its text is replaced by the text's SHA-256. For a pair that keeps
     `target`, `target_module`, `candidates`, `style` and `theorem_names`, some of which the
     attestation's subject does not hold. For a project it keeps the repository, the full commit
     and the path, which fix what the checkout holds, and the comparator configurations. For a
     native revision it keeps the revision;
   - the attestation's whole environment record (`environment`), its `tools` and `verifier`
     included. `verifier` names the binary that ran the pipeline: in production that is the
     worker's, which can be released without a new verifier image. The record also names the
     verifier image and the library image by digest, and a library rebuilt at the same revisions
     changes the digest while the environment id stays (ADR 0023);
   - `evidence.reference_sha256`, the toolchain's reference table;
   - once #158 lands, the environment replay record that the run names.

   Every input the pipeline reads to decide a verdict is in the key, and so is the replay that
   decides a listing. A field that changes the key and not the verdict only costs a miss. A test
   fails when `spec.rs` or the environment record gains a field that the key leaves out. A lookup
   needs no fetch: everything in the key is known when the request arrives.
2. **Which run answers.** The latest sealed QED run (`runner: qed`) with that key whose result is
   `pass` or `fail`. A run that faulted never answers. The response names it as `reused_from`,
   with its verification, attestation and date. No job is queued.
3. **Who sees which run.** A public run answers every request. A private run answers only its
   owner. For anyone else a private run is a miss, and the request queues as usual, so the time of
   an answer says nothing about what another owner submitted.
4. **When a run is fresh.** Re-verification sweeps never reuse a run. A client may ask for a fresh
   run (`fresh: true`), which counts against its quota.

Module records for project runs and native revisions are not decided here. Both build every
module with one `lake build` that can read the whole checkout or the generated project, so
ADR 0023's key, which names one statement file and the modules sealed before it, does not cover
them.

**The environment replay record.** ADR 0021 lists nothing from a library environment until QED
records a passing replay of the library with the run's kernel profile. `qed-verify env-replay`
and `qed-worker record-env-replay` exist. They cannot yet replay a library image, check its
modules, bind the record to the image digest and profile, or split Mathlib by module root
(#158). Once they can, the worker replays each admitted library, and each run's attestation names
the passing replay, so that the library's results can be listed.

### 4. What a warm path must keep

Decision 1 shows how much of each step is pods and copies. A warm path that removes them is not
decided here: no mechanism found so far keeps every rule below. ADR 0024 set aside pre-started
pods because a pod's mounts are fixed when it is made. Sandboxes started on a node outside
Kubernetes escape the cluster's NetworkPolicies, Pod Security, the `qed-verify` quota and the
scheduler's accounting. An agent that reads a sandbox's outputs on the node reads them outside
gVisor, where a link the step made can point at a node file.

Whatever adapter is proposed has its own ADR and keeps these rules:

- one sandbox per step, used once, as ADR 0024's "What the trust model keeps" requires;
- the same network, runtime and admission constraints as a step pod, and the `qed-verify` quota
  for every sandbox, ready or busy (ADR 0018, decisions 2 and 4);
- files move in and out under gVisor, as `collect` Jobs do, never through a process on the node;
- a sandbox holds only QED's pinned images and the environment's library image before its step,
  with no run data and no credential.

Its gate is ADR 0018's qualification: start time and memory measured on a Lean node, the attack
corpus through it, verdicts equal to the cold path's on the same inputs, and the sandbox baseline
in the attestation. A second reviewer accepts it, since it changes how a step is isolated. A
sandbox restored from a process that already imported the library is a separate question. Lean
imports a module set at once, and every step except the first challenge build also imports the
run's own modules.

### 5. Log appends leave the recording transaction

`append_log` (`crates/qed-core/src/db/record.rs`) takes `pg_advisory_xact_lock` and holds it until
the recording transaction commits, after it has written the run's theorem rows. One recording waits
for the one before it, however many workers run.

- The recording transaction inserts a pending entry, the verification id and its attestation's
  SHA-256, in the same transaction as the verdict.
- One appender, a loop of the worker under its own advisory lock, finds the pending entries that
  have no log entry and inserts their log entries, many in one short transaction. It finds them by
  joining the two tables, never by a high-water mark, since a recording can commit after a later
  one. The worker's role keeps its rights: it may insert pending entries and log entries and may
  change neither.
- A verification is listed, and shown as logged, once its log entry exists.
- `verify-log` also fails when a verification has no log entry an hour after it was recorded.

The log keeps every recorded verification: decision 5 moves the moment an entry gets its place.
A Merkle tree log with tiles replaces the chain when appends outgrow one appender, or when clients
need an inclusion proof for one entry. Heads are anchored in Rekor as now. That change needs its
own decision.

### 6. One verification resource in the API

`/api/v1` stays. `/api/v2` adds one resource for every kind of input:

| Request | Answer |
| --- | --- |
| `POST /api/v2/verifications` with an input (`source`, `pair` or `project`), an environment id or `auto`, a visibility and optional `fresh` | `200` with a reused run (decision 3), or `202` with a queued one and its `Location` |
| `GET /api/v2/verifications/{id}` | state, result, steps, attestation, `reused_from` |
| `GET /api/v2/verifications/{id}/events` | server-sent events for each step's start and end, as the run page has |
| `POST /api/v2/batches` | up to 100 of the same inputs, with one signed webhook for the batch |
| `GET /api/v2/artifacts/{sha256}` | any object a visible attestation names: export, log, compiled module, attestation |

An object the viewer may not see answers exactly as an object that does not exist, with the same
status, body and timing path, as ADR 0023's module lookup does. One token type with scopes
(`verify`, `publish`, `read:private`) and quotas covers new tokens. Existing `qed_` and `qedv_`
tokens keep working. Every error keeps its code, message and next step. The MCP server gets the
same operations.

### 7. One database until a measurement needs more

The queue stays in Postgres. Each of these is a trigger for its own decision:

- the p99 time to claim a job exceeds 100 ms at the expected rate;
- the p99 wait for a log entry exceeds 1 s after decision 5;
- a query plan of one of the busiest pages degrades as a table grows.

Content-addressed public objects (artifacts and attestations named by their SHA-256) are served
through a CDN with long cache lifetimes. A verification's page and its API answer change after the
run ends, when a witness arrives or its log entry is placed, so they get short lifetimes. A private
object is never cached outside the site (`Cache-Control: private, no-store`). The Lean pool's autoscaling ceiling follows
the budget, and the production check reports the cost of a pair in CPU seconds and GiB seconds.

## What the trust model keeps

- Every verdict still comes from a QED run of `qed-verify` with one sandbox per step. A reused
  result is that run, found by a key that holds every input of the verdict and shown with its date.
- A private input answers only its owner. Another owner's request for the same input takes as long
  as any new request.
- A warm path, when one is decided, keeps every rule of decision 4.
- The log keeps every recorded verification, and nothing is listed before its entry exists.

## Order of work

| # | Change | What it saves | Where | State |
| --- | --- | --- | --- | --- |
| 1 | #164, module replay without a scan | counted kernels from about 1,000 s a pair | stubbi/qed | merged |
| 2 | stubbi/cloud#294, eight runs at once | throughput | stubbi/cloud | merged |
| 3 | #167, wait for room | no fault when the quota is full | stubbi/qed | in review |
| 4 | #169, steps as a graph | 552 s to 266 s a pair, modeled | stubbi/qed | in review |
| 5 | #168, challenge module records | up to 158 of 366 builds in the batch | stubbi/qed | in review |
| 6 | #158, the environment replay record | lets the library's results be listed | stubbi/qed | open; changes `run_env_replay`, which #169 changes |
| 7 | Decision 1, step timings and budgets | shows each miss and its cause | stubbi/qed | after #167 and #169 |
| 8 | Decision 2, the library's reads | build and export steps, if they wait for reads | stubbi/cloud | after 7 |
| 9 | Decision 3, results reused by key | a repeated input in under 1 s | stubbi/qed | after #167, #168 and #169 |
| 10 | Decision 5, log appends outside the recording | recordings no longer wait for each other | stubbi/qed | after the worker's metric shows the wait |
| 11 | A warm path that keeps decision 4 | pod starts and copies | stubbi/qed, stubbi/cloud | needs its own ADR |
| 12 | Decision 6, `/api/v2` | one resource, webhooks, artifacts | stubbi/qed | after 9 |

## Consequences

- The production check adds one scheduled job, one query over the last day's attestations and one
  over its container metrics.
- Result reuse needs one index on the run key. A miss costs one index read.
- Pending log entries change `docs/verification.md`, "The log": a verification's entry is written
  by the appender after the recording, and listing waits for it.
- `/api/v2` doubles the API surface for a while. The OpenAPI test covers both versions.

## Not decided here

- The mechanism of a warm path, and whether its sandbox is a gVisor sandbox or a microVM.
- Reusing a library that a process already imported, for any step.
- Module records for project runs and native revisions.
- PISA stays out (ADR 0003). A fast check that does not decide a verdict is a product question.
