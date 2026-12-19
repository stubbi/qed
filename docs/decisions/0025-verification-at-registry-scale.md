# 0025: Verification at registry scale

Status: proposed, 7 Dec 2026. Builds on ADR 0018 (warm capacity), ADR 0021 (library environments
replay the run's modules), [ADR 0023](0023-reusable-modules.md) (module records reused by pair
runs, merged in #168) and [ADR 0024](0024-steps-as-a-graph.md) (a run's steps as a graph, merged
in #169). Sets targets for the time and cost of a verification, and the order of the work that
follows #167, #168 and #169. ADRs 0028, 0030 and 0031 (#172, #179 and #180) define package identity,
checks, bounded resolution and delivery. #175 orders that work.

## Context

Clients now send QED their checks instead of running Lean in their own CI. The first one sends the
pairs of its pull requests in verification batches (ADR 0017), and needs each answer sooner than
its CI gives one. QED has to plan for many such clients, and for people and agents who submit
single files.

**On 7 Dec 2026 (historical).** This section keeps the measurements the proposal started from.
They predate #167, #168, #169 and #188, and production has changed since. That day, 13 finished
pairs of a 92-pair batch in `v4.33.1-fc-9097e2f9` took a median of 35.6 minutes in production
(ADR 0024, Context). The client's CI took 120 to 134 s for the same pull requests. #164 changed
the two counted kernels, which took 580 s and 568 s of a pair; ADR 0022 measured seconds per
module under runsc on a VM, and production had not been measured since. ADR 0024 models a whole
pair at 552 s with one step at a time, 266 s as a graph, and about 142 s after its follow-ups.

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

At the time of this measurement, their split inside a production step was unrecorded. The
Kubernetes executor's wall time included the wait for its pod (`crates/qed-worker/src/kube/cluster.rs`,
`outcome_of`). Its legacy CPU and peak memory fields were zero, not measurements.

**Capacity at that measurement.** The QED Lean pool autoscales from one to four cpx52 nodes,
at most 48 vCPU and 4 × 22.3 GiB. The `qed-verify` quota holds 16 pods, 24 CPU and 80 GiB.
Since stubbi/cloud#294 the worker runs up to eight runs, and each step requests 10 GiB. Beside
the warm DaemonSets' pods, the memory quota holds seven such steps (ADR 0024). The v4.36 export
kernels peaked at 156 to 369 MiB natively on a 96 MB export. With ADR 0024's settings (six steps of a run at once), the
16-pod quota holds one run, and 26 pods would hold three.

**A model for planning.** Take 100 million accounts, and 1% of them submitting one proof a day:
1 million proofs a day, 11.6 a second on average. Plan for ten times that at peak, 116 a second. At
552 s of one reserved CPU a proof, the average alone needs about 6,400 CPUs. At 30 CPU seconds a
proof it needs about 350, and 3,500 at peak. A fresh pair is about 143 s of native work and a
standalone file about 46 s (decision 1), so 30 s assumes that most requests are answered from an
earlier run (decision 3): about four in five, if every request were a pair. The cost of a proof
has to come down by an order of magnitude before more nodes make sense. These numbers are
assumptions to plan with. They do not authorize more nodes. Stay within the approved cluster and
cost ceiling; the budgets below are what QED measures.

## Decision

### 1. Each step records where its time went

The executor records, for every step, the time until its pod ran, the time of each copy, and the
command's own wall time. It reads them from the pod's status and its own clock, and they go into
the step's record in the attestation. #188 added them: each attempt's `KubernetesAttemptTiming`
(`crates/qed-verify/src/telemetry.rs`) and the metric `qed_kubernetes_phase_seconds`
(`docs/operations.md`).

No source QED trusts gives a step's CPU time or peak memory today. The Kubernetes API reports no
usage. What the worker knows of a step pod comes from the Job it made and from the pod's status in
the API server: its requests, the container's start and end, its exit code or signal, and an
`OOMKilled` reason. Each attempt records its memory request (`memory_limit_bytes`), and this
decision adds its CPU request (`QED_STEP_CPU`) beside it. The step's `cpu_ms` and
`peak_memory_bytes` stay null (`KubernetesStepTiming`; `docs/verification.md`, "Kubernetes
(production)"). They never come from the step. A stats file the measuring shim
(`qed-verify measure`) wrote inside the pod would be the step's own claim, since the step can
create the file first.

The cluster only samples CPU and memory. Since stubbi/cloud#428, VictoriaMetrics keeps three
cadvisor series for each pod cgroup in `qed-verify` on the Lean nodes:
`container_cpu_usage_seconds_total`, `container_memory_max_usage_bytes` and
`container_memory_working_set_bytes`. It scrapes them every 15 s from values the kubelet refreshes
every 10 to 15 s. The last sample can come about 30 s before a pod ends, and a short step pod may
have one sample or none. So the series give a lower bound on a long pod's CPU time and peak
memory, never a step's total. The production check may report them as lower bounds, each matched
to the exact Pod UID of its attempt through the cgroup's `id`. They stay out of the attestation,
and no budget uses them.

A source that sees a pod's whole life is proposed here and not built: the pod cgroup's own CPU and
peak memory totals, read on the node when the pod ends and before the kubelet removes the cgroup.
Such a reader runs outside gVisor, so it reads only those counters and never a step's files. It is
a new component on the Lean nodes in stubbi/cloud and needs its own decision (#185). Until it
exists, the budgets below cover time and reserved resources only.

The worker exports the wait for a log entry (decision 5) as a metric of its own, since it happens
after the attestation is sealed.

A scheduled production check then reads the last day's attestations and metrics and reports these
budgets, first as reports and as failures once a week of runs meets them:

| Request | Budget |
| --- | --- |
| A fully resolved, authorized request answered from an earlier run (decision 3) | under 1 s |
| A pair with its exact closure already admitted | p50 under 120 s and p95 under 240 s from submission to sealed result |
| A standalone file with its exact closure already admitted | p50 under 60 s |
| A step's time outside its command | under 10% of the step |

Measure the end-to-end time of unresolved requests too. Report resolution, dependency work,
checks, admission, mount readiness, verification and log wait separately. A request held for a
new dependency is still waiting for an answer. Do not count a pending receipt as a completed run.

In ADR 0024's graph the native critical path of a pair is about 96 s, so the pair's p50 leaves
about 24 s for everything outside the commands. A standalone file's native work is about 46 s:
build 18 s, export 8 s and kernels about 20 s. The production check also reports what a pair
reserves: each step's requests times its container's wall time, in CPU seconds and GiB seconds.
That budget follows the first week of reports. The five steps above took 73 s natively, and the
advisory export kernels about 70 s more. A pair cannot cost less than that without reuse
(decision 3).

### 2. Measure the library's reads before changing the nodes

Decision 1's timings show how far a build or export step's container wall time lies above the
same command's native time. Without a CPU total for the whole pod, that gap does not say whether
the step waits for reads or runs slower under gVisor. So measure the reads directly on one Lean
node: the same step with a cold and with a warm page cache. If build and export steps wait for
reads, measure reuse of the admitted closure on the existing Lean nodes before changing capacity.
ADR 0031 delivers reusable package layers, so measure actual pulls, unpacked bytes and warm paths
across closures as well as page cache. Do not warm every closure.
Two facts bound that change. Page cache is charged to the memory cgroup of the process that reads
it. So `qed-library-warm` at its 64Mi limit keeps about 64 MiB cached. A limit large enough for
5 GB counts against the `qed-verify` quota, which the steps fill. On the other hand, pages a
finished step read may stay cached on the node after its pod ends. Then the change would only
help on a new node. The measurement decides between these. The runsc settings #163 listed for
the library's image volume (directfs, `overlay2`, file access mode for mounts) are measured in the
same window, one at a time.

### 3. A request is accepted before its verification identity is known

ADR 0023 reuses compiled challenge modules. This decision reuses whole sealed results, after
ADR 0028's package records and ADR 0031's pinned closure resolution and delivery. Mathlib, Formal
Conjectures and every other Lean package use the same records and rules. No package is added by
name or assumed present. The existing source-built library image is a bridge for its exact
admitted inputs only; it cannot resolve a new arbitrary closure.

**Receipt idempotency.** A request has a receipt identity as soon as QED accepts its bounded
payload. A client may supply an idempotency key, scoped to its authenticated owner. Bind it to
the SHA-256 of the RFC 8785 canonical `qed.verification-request/v1` payload, including the input
bytes or their hashes, requested source and dependency references, toolchain, requested visibility,
provenance and `fresh`. A retry of the same key and payload returns the same request resource
and its current state. The
same key with a different payload is a conflict (`409`). Without a key the server creates a new receipt.
A new receipt can request a fresh run; retrying that receipt does not queue another. A receipt
key is not a verdict key, a build identity or proof that dependencies are present. Return the
receipt while resolution or dependency work remains.

**Resolution and pending work.** The resolver pins the source tree, package subdirectories,
repository commits, exact toolchain and build profile manifests and every transitive dependency
edge under ADRs 0028 and 0031. It does not run a lakefile in the worker. Bounded, isolated
resolution and fetch Jobs use ADR 0030's network and credential boundaries. Build and replay
steps fetch no dependencies and have no credentials. A missing or unsupported
input gives a recorded state and reason, never a substituted package or a privileged fallback.
Unknown but resolvable packages queue the missing builds in dependency order. A toolchain whose
checker profile or toolchain records are not yet qualified remains pending or unsupported.
Cycles, conflicting pins, duplicate module roots and path escapes are resolution errors under
ADR 0031. Admission is automatic under its signed, fail-closed policy, with no per-digest GitOps
approval or manual verdict.

| Request state | What remains |
| --- | --- |
| `pending_resolution` | Resolve references to immutable source, toolchain and dependency pins. |
| `pending_dependencies`, phase `build` | Build the missing package keys and seal their exact output manifests. |
| `pending_dependencies`, phase `check` | Record the current checks and required replay records on those bytes. |
| `pending_dependencies`, phase `admit` | Qualify and admit the exact signed closure delivery for the intended platform and runtime. |
| `pending_dependencies`, phase `mount` | Secure an eligible delivery route for the exact admitted read-only view. A step later records and checks its actual mount. |
| `queued` | The resolved lookup has no reusable result (or a fresh run was requested). All required checks, entitlement and admission are known. A verify job is eligible to wait for room. |
| `running` | Verify the sealed inputs under the required checker policy, binding each step to its actual admitted mount. |
| `finished` | The sealed result or a named reused run. |
| `blocked`, `unsupported` | The receipt cannot proceed, with a reason and next step. It has no verification verdict. |

The phases expose a bounded summary of missing dependencies and their status within the
requester's visibility scope. A failed build, unresolvable package or unsupported private route
stays blocked with a reason and next step. A pending or rejected check is never acceptance.
An admitted whole package may contain a recorded rejected module. ADR 0028 requires current
acceptance of every module of the run's actual import closure before listing.
Only a ready verification consumes a user verify slot, lease or PVC. Recheck current admission
and entitlement before leasing it and before accepting a step's read-back and result. The
dependency worker uses ADR 0030's durable, fair gate: background work uses spare capacity, and
demanded dependency work gets a bounded turn even while ready user runs wait. The existing
approved resources bound both kinds of work. If those bounds cannot meet a target, report it or
hold the route. No new infrastructure purchase follows from accepting a request.

**Bounded batches.** ADR 0031 proposes initial per-request limits of 256 distinct packages,
depth 32, 4,096 edges, 16 MiB graph metadata, 512 fetch allocations and 30 minutes of active
resolution. The 100-input batch limit alone does not bound dependency expansion. For the first
qualification, cap the aggregate graph of a batch at 1,024 distinct package identities, 16,384 edges,
64 MiB metadata, 2,048 fetch allocations and 120 minutes of active resolution summed over its
Jobs, while each member still has its own limits. Enforce finite per-owner concurrent receipts,
graphs, build hours and queued dependency work before expansion. These are pilot policy bounds,
not measured capacity.
Count receipts, graph metadata and requested dependencies against the caller's quotas regardless
of reuse. Within an authorized scope, one exact build key shares one pending build; that saving
cannot bypass the batch or owner limits. On exhaustion record the limit and stop expansion,
without dropping a dependency or queuing an incomplete verification.

**Resolved verification key.** After resolution, form a separate SHA-256 of RFC 8785 canonical
`qed.verification-key/v1` JSON. It binds:

- the exact normalized spec the run will check (`spec.json`, `crates/qed-verify/src/spec.rs`),
  excluding provenance fields only (`source`, `external_id`, `origin`). Preserve each source file's
  module, path, place in the list and text SHA-256. For a pair keep `target`, `target_module`,
  `candidates`, `style` and `theorem_names`. For a project keep the repository, full commit,
  canonical path, checked-out source tree and file digests, and comparator configurations. For a
  native revision keep the complete pinned/generated inputs, not a revision label alone;
- the SHA-256 of the exact signed closure manifest (`qed.closure/v1`, ADR 0031), including the full
  toolchain manifest (`qed.toolchain-manifest/v1`) and build profile
  (`qed.package-build-profile/v1`) digests, platform, ordered selected package manifest digests,
  dependency edges, module roots and file hashes. ADR 0028 separates package build keys
  (`qed.package-build/v2`) and output manifests (`qed.package-version/v2`). Two byte-distinct
  builds of an input key are distinct choices. Pin the eligible manifest selected by the recorded
  policy; retries and adoption use that choice. Bind the signed delivery and admission record
  digests (`qed.library-admission/v1`), including the concrete OCI leaf, config, ordered layers,
  expected file listing and runtime/layout fingerprint. Do not substitute a platform, a new
  build or a tag;
- the complete checker policy and attestation environment record: verifier binaries and images
  by digest, toolchain, kernel binaries, arguments, counted/advisory policy, comparator and axiom
  policy, and the selected replay policy, including its allowed modes and fallback rules. The
  worker's verifier binary can change without the step image changing. Include both. Actual
  replay attempts and modes are recorded in the attestation; a result outside the selected
  policy cannot answer a request. The bridge for an old library uses its exact image, file and
  tool identities and current required replay evidence;
- `evidence.reference_sha256` and the exact required sealed module-check, package replay and
  listing-check record identities under the current profile (ADR 0028), including exact import
  view mode and module part coverage. Bind the selected immutable check records and the
  admission policy version. Use the closure's required records
  conservatively if the final import subset is not known before the build. A changed relevant
  check, reference table, policy, dependency, delivery or file digest is a different identity.

Version the key schema when the inputs change. Test that a new input-bearing spec or environment
field cannot be silently omitted. An exact supplied closure may be resolved at receipt if all
records and current admissions already exist. The key is looked up only within the authorized
visibility and entitlement scope; digest possession is not authorization. Otherwise resolution
and dependency work precede the lookup. Do not claim a cache hit, reuse an earlier verdict or
promise a fast answer before the exact key and its current authorizations, checks and admissions
are known. A valid signed record that was later revoked is historical evidence, not authority
to run or reuse new results.

**Which run answers.** Use the latest sealed QED run (`runner: qed`) with the exact resolved key
and authorized visibility, whose result is `pass` or `fail`. A fault never answers. The response
names the original verification, attestation and date as `reused_from`; no new verdict is made.
The same scope may coalesce identical non-fresh pending verification work after the exact identity
is known. Sweeps and new `fresh: true` receipts never reuse or coalesce a verification and count
against quota. They may still share eligible dependency builds. The receipt's own idempotent retry
returns that receipt.

**Visibility.** The request, resolved-key lookup and dependency deduplication carry their
visibility and entitlement scope. Public reuse requires explicit public visibility and rights to
redistribute the input, the closure, every transitive package and its artifacts and the result.
A fetchable repository or a digest is not evidence of such rights. A private request may use an
independently public admitted closure without publishing its submission, association or result.
Private full-result and graph lookups remain owner- and entitlement-scoped. An unauthorized
private hit follows the same lookup and response path as a miss, without an existence or timing
hint, including lookup by digest. Never query another owner's private cache as part of that path.
ADR 0031's initial delivery route is public; a private or nonredistributable closure waits or is
unsupported until its separate private delivery route is qualified. This does not exclude an
ordinary public package because of its name.

Module records for project runs and native revisions are not decided here. Both can build many
modules while reading the whole checkout or generated project, so ADR 0023's narrow per-file key
is insufficient. Whole-result reuse needs the resolved identity above even when no per-module
reuse is available.

**Acceptance.** Repeat a receipt before and after resolution and show that it returns the same
resource. Reject a different payload under the same receipt key. A new fresh receipt must run
again, while an idempotent retry of it must not. Resolve two projects with an
ordinary shared package and different transitive pins, and build the common eligible package
once. Show separate keys for changed toolchain artifacts, build profile, source path, selected
byte-distinct manifests, checker policy, module import-view mode and part coverage, reference
and replay records; pin the first selected manifest during retries and adoption. Hold a request
with an unresolved dependency, pending check, unadmitted delivery or expired admission; none
may claim a cache hit or lease a verifier. Exhaust a batch graph limit without a verification
slot being used. Verify that public or other-owner lookup cannot distinguish a private digest
from a missing one. Assert that the API, MCP, Lake client and worker consume the same signed
closure and file digests. An old attestation remains immutable; it cannot be used to satisfy a changed or revoked identity.

### 4. What a warm path must keep

Decision 1 shows how much of each step is pods and copies. A warm path that removes them is not
decided here: no mechanism found so far keeps every rule below. ADR 0024 set aside pre-started
pods because a pod's mounts are fixed when it is made. Sandboxes started on a node outside
Kubernetes escape the cluster's NetworkPolicies, Pod Security, the `qed-verify` quota and the
scheduler's accounting. An agent that reads a sandbox's outputs on the node reads them outside
gVisor, where a link the step made can point at a node file.

Whatever adapter is proposed has its own ADR and keeps these rules:

- one sandbox per step, used once, as ADR 0024's "What the trust model keeps" requires;
- a command's exit code or signal comes from outside its sandbox, never from the step or its log.
  For a step pod it comes from the container's status in the API server (`outcome_of`,
  `crates/qed-worker/src/kube/cluster.rs`); for a member of a pair group, from a supervisor the
  member cannot reach (ADR 0046). An adapter reports it through such a supervisor (ADR 0018,
  decision 2; ADR 0024, "What the trust model keeps");
- the same network, runtime and admission constraints as a step pod, and the `qed-verify` quota
  for every sandbox, ready or busy (ADR 0018, decisions 2 and 4);
- no transfer runs in the command's sandbox. Files move in and out in a sandbox of their own under
  gVisor, as `collect` Jobs do, never through a process on the node. A copy's pre-signed URLs are
  credentials for the staging bucket, so they never enter the command's sandbox
  (`crates/qed-worker/src/kube/mod.rs`, header);
- a sandbox is leased to one step of one attempt, fenced by a generation of its own. Each attempt
  is a new run with its own id (`crates/qed-worker/src/verify.rs`). The worker records a result
  only in a transaction that still holds the job (`jobs::lock_running`,
  `crates/qed-core/src/db/jobs.rs`), and it checks the sandbox's lease against that attempt and
  step in the same transaction. A late result from an expired or abandoned attempt records
  nothing, and a sandbox whose command may have started is never leased again (ADR 0018,
  decision 3);
- a sandbox holds only QED's pinned images and the exact admitted library delivery before its
  step, with no run data and no credential. ADR 0031 defines the package-layer delivery's
  qualification. A warm sandbox is a separate decision.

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

For public recordings:

- The recording transaction inserts a pending entry, the verification id and its attestation's
  SHA-256, in the same transaction as the verdict.
- One appender, a loop of the worker under its own advisory lock, finds the pending entries that
  have no log entry and inserts their log entries, many in one short transaction. It finds them by
  joining the two tables, never by a high-water mark, since a recording can commit after a later
  one. The worker's role keeps its rights: it may insert pending entries and log entries and may
  change neither.
- A verification is listed, and shown as logged, once its log entry exists.
- `verify-log` also fails when a verification has no log entry an hour after it was recorded.

The public log keeps every public recorded verification: decision 5 moves the moment an entry
gets its place. No new private evidence route is decided here. That route needs a separate
reviewed design under ADR 0031; no private manifest or association enters the public log.
A Merkle tree log with tiles replaces the chain when appends outgrow one appender, or when clients
need an inclusion proof for one entry. Heads are anchored in Rekor as now. That change needs its
own decision.

### 6. One verification resource in the API

`/api/v1` stays. `/api/v2` adds one resource for every kind of input. The API accepts an exact
closure digest, or the inputs from which the resolver pins the closure (decision 3). The existing
admitted image bridge may identify its exact known inputs. `auto` resolves the submitted
references and does not add packages by convention.

| Request | Answer |
| --- | --- |
| `POST /api/v2/verifications` with an input (`source`, `pair` or `project`), toolchain and dependency pins or an exact closure, visibility, optional receipt idempotency key and `fresh` | `200` with an idempotent receipt's current state or a reused sealed result after the exact authorized resolved lookup; otherwise `202` with a receipt and its `Location` (decision 3) |
| `GET /api/v2/verifications/{id}` | Receipt state, pending dependency phase and reason, exact resolved identity when known, result, steps, attestation, `reused_from` |
| `GET /api/v2/verifications/{id}/events` | Server-sent state transitions and each step's start and end, as the run page has |
| `POST /api/v2/batches` | Up to 100 of the same inputs subject to the aggregate graph and owner quotas, with one signed webhook for the batch |
| `GET /api/v2/artifacts/{sha256}` | An object a visible attestation or authorized admitted manifest names: export, log, compiled module, file or attestation |

Package manifests, closure manifests and Lake mappings use ADR 0031's endpoints. The worker,
API, MCP and Lake client use the same signed canonical manifest SHA-256s, module roots and exact
file SHA-256s. Return the same visibility-scoped dependency states and immutable identities to
people and agents. Lake verifies the manifest and each downloaded file by SHA-256 before using
its mappings; the Lake hash alone is insufficient. The worker binds its actual mounted delivery
and read-back to the same admission. Neither a client-supplied compiled file nor a build cache's
claim of acceptance establishes a verdict. Source builds and checks stay in QED's isolated path.

An object the viewer may not see follows the same status, body and lookup path as an object
that does not exist, as ADR 0023's module lookup does. Private byte identity permits neither a
public lookup nor reuse across unauthorized owners. One token type with scopes (`verify`,
`publish`, `read:private`) and quotas covers new tokens. Existing `qed_` and `qedv_` tokens keep
working. Every error keeps its code, message and next step. The MCP server gets the same
operations, not a separate resolver or evidence path.

### 7. One database until a measurement needs more

The queue stays in Postgres. Each of these is a trigger for its own decision:

- the p99 time to claim a job exceeds 100 ms at the expected rate;
- the p99 wait for a log entry exceeds 1 s after decision 5;
- a query plan of one of the busiest pages degrades as a table grows.

Only explicitly public, redistributable content-addressed objects (artifacts and attestations
named by their SHA-256) are served through a CDN with long cache lifetimes. A verification's page
and its API answer change after the run ends, when a witness arrives or its log entry is placed,
so they get short lifetimes. A private object or association never enters public images,
manifests, indexes, logs or caches. An approved private delivery path uses
`Cache-Control: private, no-store`. Keep the existing approved Lean pool ceiling. Measure the
costs and queue states before a separate reviewed capacity decision.
The production check reports what a pair reserves in CPU seconds and GiB seconds (decision 1).

## What the trust model keeps

- Every verdict still comes from a QED run of `qed-verify` with one sandbox per step. A reused
  result is that run, found by its exact fully resolved key and current checks and admission,
  shown with its date. A receipt or pending dependency never decides a verdict.
- A private input answers only its entitled owner. Other owners see no hit or existence hint.
  Public reuse requires public entitlement for the entire closure and result.
- A warm path, when one is decided, keeps every rule of decision 4.
- The public log keeps every recorded public verification. Nothing is listed before its entry
  exists. An unapproved private delivery or evidence path supplies no public listing.

## Order of work

| # | Change | What it saves | Where | State |
| --- | --- | --- | --- | --- |
| 1 | #164, module replay without a scan | counted kernels from about 1,000 s a pair | stubbi/qed | merged |
| 2 | stubbi/cloud#294, eight runs at once | throughput | stubbi/cloud | merged |
| 3 | #167, wait for room | no fault when the quota is full | stubbi/qed | merged |
| 4 | #169, steps as a graph | 552 s to 266 s a pair, modeled | stubbi/qed | merged |
| 5 | #168, challenge module records | up to 158 of 366 builds in the batch | stubbi/qed | merged |
| 6 | #175, exact package records, resolution, checks and admitted delivery (ADRs 0028, 0030, 0031; replaces #158) | reuse checked packages across closures without substituting dependencies | stubbi/qed, stubbi/cloud | proposed; includes pending states and artifact endpoints |
| 7 | Decision 1, step timings and budgets | shows each miss and its cause | stubbi/qed | timings merged in #188; CPU request, budgets and their check open |
| 8 | Decision 2, the library's reads | build and export steps, if they wait for reads | stubbi/cloud | after 7 |
| 9 | Decision 3, receipt and resolved verification keys | target: a fully resolved, authorized hit in under 1 s | stubbi/qed | receipt and pending states with 6; whole-result reuse after 6 and its required records |
| 10 | Decision 5, log appends outside the recording | recordings no longer wait for each other | stubbi/qed | after the worker's metric shows the wait |
| 11 | A warm path that keeps decision 4 | pod starts and copies | stubbi/qed, stubbi/cloud | needs its own ADR |
| 12 | Decision 6, `/api/v2` | one resource, pending states, webhooks and artifacts | stubbi/qed | receipt/dependency and artifact API with 6; reused result once 9 is qualified |

## Consequences

- The production check adds one scheduled job, one query over the last day's attestations and one
  over the cadvisor series of decision 1, whose figures are lower bounds.
- Receipt idempotency and authorized exact verification keys need separate indexes. Package and
  closure identities support bounded dependency lookups. A resolved-key lookup is index-backed
  after checking current scope, checks and admission. Unresolved work also needs resolution,
  builds, checks and admission. Measure both paths.
- Pending log entries change `docs/verification.md`, "The log": a verification's entry is written
  by the appender after the recording, and listing waits for it.
- `/api/v2` doubles the API surface for a while. The OpenAPI test covers both versions.

## Not decided here

- The mechanism of a warm path, and whether its sandbox is a gVisor sandbox or a microVM.
- Reusing a library that a process already imported, for any step.
- Module records for project runs and native revisions.
- PISA stays out (ADR 0003). A fast check that does not decide a verdict is a product question.
