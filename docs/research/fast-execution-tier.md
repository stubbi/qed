# A fast execution tier for fresh proofs

Status: research proposal, 8 Dec 2026. No deployment, idle slot, new storage
or privilege is authorized by this document.

## Evidence and target

The hosted ordinary Init → A → B → fresh C experiment (#205, run
48078496384) checked both dependency kernels once, then compiled each
new C source and checked its exact sealed module. Fresh build took
0.473–0.483 s, export 0.867–0.934 s, modcheck 0.085–0.094 s, and counted
module replay 0.416–0.517 s per kernel. Full closure replay took
35–36 s and 56–58 s. The five fresh-command durations sum to 2.35–2.38 s.
This excludes scheduling, collection, reference and axiom analysis,
advisory kernels, registry admission, queue and the seal. It is a small
fixture, not a complete QED verdict or a production latency measurement.

The three clean 7e0abf8 pair runs had initial collector Job intervals
of 24.16–27.92 s, with zero seconds of runtime-reported container work.
Their Pod start-to-container-start intervals were 18–22 s. These include
mount preparation, image and container startup, and timestamp uncertainty;
they do not isolate CSI attachment. Some later collector Jobs took
2–5 s with little container work. Current source verification starts
separate build, modcheck, export and kernel Jobs; collectors move data
before and after them. A cold first collector alone exceeds the proposed
10–15 s target.

The target is a representative fresh proof with already qualified,
entitled and materialized stable dependencies. Unknown package builds,
new toolchains, large proofs and queue delays have their own measured
budgets. An exact result lookup is a different operation. Every fresh
verification still builds, exports, checks all required kernels and
axioms and seals its result, as AGENTS.md and ADR 0006 require.

Always report two clocks:

- **Setup-inclusive:** request receipt through the sealed result, including
  dependencies, scratch provisioning, waiting, preparation and all checks.
- **Ready-slot:** receipt through the sealed result when an exact already
  prepared blank slot exists. Report preparation time and resource occupancy
  separately. Never label a measured warm tail as setup-inclusive.

## First measurement: existing runtime and permission boundary

Keep one fresh gVisor sandbox per step. On disposable hosted runsc, record
create, start, child execution, final status observation and cleanup as
separate monotonic intervals. Use exact signed inputs and cgroup
enforcement. Reuse the generic fixture's checked closure, compile a
different C source each repeat and run the actual full step graph,
including the trusted analysis and advisory profile where qualified.
Direct host staging on that disposable machine is only a lifecycle
lower-bound experiment; it is not a proposal for production host access.
Do not claim end-to-end latency from the counted-only measurement.

Kubernetes currently polls Job/Pod status every two seconds before
starting log follow. The existing namespaced worker Role already permits
Pod watch. Trial a default-off exact selector with one bounded watch as
a wake hint only: use the list's resourceVersion, exact controller Job
name and UID, and wake only on an explicit post-Pending status. Keep
every ordinary direct status read, deadline, fault, log and room rule.
An error, expired watch, absent identity or unsupported event uses the
ordinary cadence. Measure API calls, actual startup/terminal observations,
complete result latency and unaffected unselected runs. No RBAC change.

## One-time scratch readiness

A first narrow storage experiment can prepare one new 20 GiB claim and
a trusted run-local preparation holder using an existing admitted run slot.
It is not a generic warm DaemonSet. If the existing admission cannot
express the exact preparation Job, hold the experiment for review. Measure claim
create, bind, holder scheduling, mount/container readiness and confirmed
blank state. The holder has no submission data or credentials and no new
network permission. Use the exact claim UID and node. Keep the holder
live until the first run Job's mount is confirmed; require the same node
while it is live. Do not reuse the volume for another run. Retire the
holder with the run's existing cleanup and confirm authoritative drain,
including closure of create authority and absence of every Job, Pod and
claim. A delete response alone is not drain.

Compare the same ordinary proof with normal provisioning and preparation
begun before the proof. Count the preparation time and resource cost.
This does not require any standing idle pool or higher quota. Only if
ready-slot measurements meet the target and the owner approves the
additional idle storage/holder occupancy may a later capacity proposal
maintain a small stock of one-use blank slots. Do not increase node floor,
quota or retained volume count in this experiment.

Do not replace per-run scratch with one shared persistent tenant volume.
Logical subpaths alone do not enforce independent storage/inode budgets,
or prove stale mount and writer closure. A future shared design would need
exact per-run subtree creation, unique never-reused allocation identity,
independent resource enforcement and authoritative cleanup. No candidate
or generic idle shell may mount a shared scratch root.

## Per-run trusted collector session

After measuring readiness, qualify a trusted collector held for just one
run. It is a separate pinned gVisor Pod, with only the existing collector
egress to staging and the run's own claim. It keeps attachment live and
avoids starting a new collector Job per transfer. Each verifier operation
still runs in a separate new network-denied sandbox with its exact old
RO/RW mounts. Do not place the collector in a verifier Pod: containers
inside one gVisor sandbox share its Sentry and network stack.

The worker binds a per-run generation and bounded sequence of plan slots
before starting the collector. A slot's scoped, short-lived staging GET
and result PUT URLs cannot grant a general bucket credential. The worker
signs the exact sequence/generation and plan digest with a per-run key;
the collector verifies the plan against that authorized identity and the
existing archive, path, byte-length and SHA-256 rules. Keep control state
and any ephemeral acknowledgement credential outside the run volume.
An acknowledgement binds the operation result, exact plan hash, run
generation and sequence under a per-run authentication key, and uses its
unique scoped PUT URL. The collector checks the same signed archive
length, digest and paths for copy-in. The worker verifies the ack before
updating the tracked volume map, and for copy-out independently downloads
and checks the exact bounded archive. This preserves the existing
trusted-collector boundary rather than claiming the worker can directly
inspect the mounted volume. No mutable latest-plan inference, arbitrary command channel,
Kubernetes exec/token or network access for a verifier is allowed.

Use existing worker path claims and copy serialization. A missing or
inconsistent acknowledgement, expired session, lost node or collector
failure faults/defers the entire run under the existing policy. Do not
silently create a replacement while its old submission may still execute.
Close the session and every granted operation authoritatively before
disposing of its claim. This needs ADR 0040's durable grant/reconciliation
work and a separate trust-boundary review; it is not an activated adapter.

## Qualification

Measure three or more matched serial and concurrent cohorts with the
same signed image, closed dependency identity, exact input bytes,
required proof checks, resources and original scheduler policy. Include
a natural cold setup, existing-node setup, and a truly ready one-use
slot. Record preparation-inclusive and ready tails, each step/collector
phase, raw/wire bytes and SHA-256, complete kernel/axiom/seal evidence,
API and object request counts, slot memory/CPU/storage occupancy,
failures, queue wait and drain outcome. Repeat enough to report honest
percentiles; do not subtract overlapped intervals or claim savings from
a smaller Job count. No new idle spend or production change without
approval and two clean independent reviews.

A prepared memory snapshot remains a different research track. ADR 0018
requires dependency-only state, exact lineage, resource/network limits
and fresh isolated instances; no long-lived untrusted Lean process.
The [gVisor checkpoint guide](https://gvisor.dev/docs/user_guide/checkpoint_restore/)
describes direct runsc restore, but Docker restores into the same
container and does not establish a Kubernetes clone-and-new-mount
mechanism. The documented [opt-in root-container-free mode](https://gvisor.dev/docs/user_guide/no_root_container/)
also needs exact release and containerd shim qualification, and does not
eliminate storage setup. Do not change the
runtime flags or infer capability from these upstream guides.
