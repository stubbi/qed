# 0016 Warm verification capacity

Status: proposed, 6 Dec 2026. Configuration and rollout contract. The first phase can ship through GitOps; the disposable sandbox adapter remains a separate
qualification and implementation.

## Context

QED verifies a project revision or a statement and solution pair. The worker leases work
from Postgres, selects the pinned environment and calls its executor. In production,
`KubeExecutor` creates a separate gVisor Job for each command and additional Jobs to move
files. The Lean node pool can scale to zero. See [verification.md](../verification.md),
[ADR 0006](0006-step-pod-is-the-sandbox.md) and [ADR 0008](0008-environment-images.md).

For many small submissions with the same environment, node provisioning, image pulls,
volume provisioning, data transfer, process startup and import loading can cost more than
checking the proof. Each cost needs a separate measurement. A warm node does not imply a
warm Lean process.

This is an executor feature for all sources of proofs. The API, scheduling priority,
verification policy, recorded evidence and registry listing rules stay the same.

## Decision

### 1. Reserve capacity before it is needed

Use the existing dedicated Lean node pool. The infrastructure repository already exposes
`qed_lean_min_nodes`, `qed_lean_max_nodes` and `qed_lean_server_type`. The operator may set the minimum to zero for scale-to-zero. The first production rollout
proposes reserving one node through GitOps, within the existing approved budget. Use the node autoscaler for additional capacity and retain its
approved ceiling. Do not create a second autoscaler for the nodes.

Make the current pinned verifier and active, qualified environment images available on
those nodes before work arrives. Use a restricted image preparation mechanism approved by
the infrastructure admission policy. It runs only trusted initialization, uses no
submission data or credentials and cannot write a shared Lean build cache. Use immutable
image digests. The environment still has to satisfy its replay qualification before use.
Refresh on digest changes and account for image storage and garbage collection.

The existing Jobs remain the first warm execution path. They retain their per-step
volumes, policy, deadlines and isolation. Measure node and image warming separately from
sandbox initialization. This phase does not implement idle sandbox slots and needs neither
`QED_WARM_POOLS_FILE` nor a new trusted verdict path.

### 2. Add a single-use sandbox pool only behind the executor

A pool maintains a bounded number of prepared, disposable execution slots. The existing
Postgres queue remains the source of work. A slot is matched to one exact eligible
command, leased once and destroyed after use: success, rejection, cancellation, timeout
or infrastructure fault. Replenish from the trusted baseline; never return an executed
sandbox to the ready set. A warm pool does not replace the worker, the signer, the queue
or the verifier.

Ordinary Kubernetes pods cannot change their volume mounts after creation. A generic idle
pod with access to every run's volume would violate ADR 0006. Do not implement the warm
pool as a Deployment of generic shells or reuse a pod by copying another run into it.
The initial Kubernetes implementation warms nodes and images and creates each existing
Job only after its attempt owns the run and trusted input staging has completed. A Job
starts when its pod is scheduled; a suspended Job has no prepared pod. The run volume is
ReadWriteOnce and the executor serializes its transfer state. Keep that serialization;
parallel step startup requires separately qualified disjoint mounts and scheduling. The
existing cold Job path is the fallback. This phase does not implement `min_idle` slots.

A prepared sandbox adapter may maintain idle, submission-free instances or restore a
snapshot made after loading trusted libraries. Record the snapshot lineage and qualification
  with its baseline digest and exclude credentials and tenant state. Qualify that adapter before enabling it.
It must bind the exact step inputs and outputs with the same restrictions as a step pod,
report command status through an independently trusted supervisor, and enforce the same
network and runtime constraints. A snapshot may contain only the trusted environment
and runtime state; it may contain no run data. Start a fresh isolated instance for each
submission command and dispose of it after the command. Do not reuse a long-lived Lean
REPL across untrusted submissions. Require a capability check at startup before enabling
idle-slot settings. With an unqualified adapter, refuse a nonempty enabled pool
configuration and keep the supported cold configuration available. Memory snapshotting
is an experiment, not a dependency of the first release. No new isolation runtime is
selected in this decision.

Use the executor port for this change. The verifier still defines the steps and counts
all the kernels required by the selected profile. Do not combine steps across a trust
boundary, skip an export or replace the counted verdict with a fast preliminary check.

### 3. Match and fence capacity

Pool identity includes the verifier image digest, environment descriptor and qualified
image digests, kernel profile, runtime class, resource class and step policy. Commands
with different mount, egress, resource or isolation requirements cannot share a prepared
sandbox. Only an exact match is warm. A qualified environment with no configured pool takes the
existing cold path. An unsupported environment retains its existing status. A pool miss is not a rejected proof.

Separate the slot life cycle from the job queue. A slot is preparing, ready, leased,
draining or disposed. Readiness requires successful trusted initialization, the expected
identity and resource limits. A lease is tied to the existing job attempt and step and
is fenced by a unique generation. Use one transactional allocator in Postgres, with
unique active ownership and expiring leases. The trusted supervisor binds
outputs and independently observed termination status to the slot identity, attempt and
step. The worker checks this binding and current attempt ownership in the same database
transaction that publishes the verdict and appends its evidence. Retries claim a fresh
slot or use the cold executor; late results from an abandoned or expired attempt cannot
publish a verdict. Never reassign a slot
whose previous execution might have started. On uncertain ownership, dispose of it.

Reconcile after crashes and rollouts. Count starting, ready, leased and draining capacity
against the cap until termination is confirmed. Retire a pool's old digest instead of
retagging it. Let in-flight runs finish on their recorded environment within existing
deadlines; do not start new work on a retiring pool. An emergency drain stops new leases
and cancels or completes work according to the existing cancellation policy. The cold
executor remains available for qualified work unless explicitly paused as well.

### 4. Scheduling and settings

Keep scheduling and existing `QED_CLASSES` cost-class limits. Those limits are currently
per worker process. Introduce a shared admission limit before adding worker replicas;
reserve memory and CPU for each concurrent command, including collectors. A ready slot
is not a new entitlement to run another verification. The allocator observes per-class
limits, Kubernetes quotas, node capacity and a global cap; a warm pool cannot bypass any.
Admission counts resource requests, including CPU, memory, ephemeral storage and volume
quota, across ready and busy warm slots, ordinary Jobs and collect Jobs. Reserve enough
headroom for at least one eligible cold command and the collectors needed to complete
active work. Give active commands and their collectors admission priority over idle
preparation; if headroom is consumed, retire unused idle slots before admitting more
preparation. Never wait for a warm slot while holding the resources required to complete
its preparation or staging. Per-pool minima are best effort under resource pressure.
The ordinary executor has its own existing admission limits even when warm caps are zero.
Serve the existing leased queue in its normal priority and age order with bounded
waiting for other eligible classes. A fast lane, if
needed later, requires a separate scheduling decision.

Reuse the existing infrastructure and worker settings:

| Setting | Meaning |
| --- | --- |
| `qed_lean_min_nodes` | always-on nodes; 0 retains scale to zero |
| `qed_lean_max_nodes` | infrastructure capacity ceiling and cost bound |
| `qed_lean_server_type` | node sizing |
| `QED_CLASSES` | concurrent verification runs by cost class; 0 parks a class |
| `QED_LEASE_SECS` | job ownership lease |
| `QED_SHUTDOWN_GRACE_SECS` | worker shutdown policy |
| `QED_VERIFY_IMAGE`, `QED_ENVIRONMENTS`, `QED_VERIFY_RUNTIME_CLASS` | qualified environment identity |

Only for a qualified disposable sandbox adapter, add an optional `QED_WARM_POOLS_FILE` pointing to a
versioned JSON file supplied through GitOps. Keep the environment identity derived from
QED's qualified descriptors rather than accepting arbitrary image references. Start with
one entry per supported environment, class and step policy. An empty or absent file is
cold-only. Example of the proposed schema (illustrative; no environment is enabled):

```json
{
  "version": 1,
  "max_total_slots": 4,
  "max_idle_slots": 2,
  "pools": [
    {
      "environment": "qualified-environment-id",
      "class": "S",
      "step_policy": "build",
      "min_idle": 1,
      "max_total": 2,
      "idle_ttl_secs": 300,
      "max_age_secs": 1800,
      "prepare_timeout_secs": 120
    }
  ]
}
```

These are example limits for a pilot, not production sizing. The file is validated at
startup and changes apply by a controlled rollout. Unknown fields, duplicate pool keys,
unsupported policies/environments, invalid durations and negative or inconsistent counts
fail configuration validation. Zero minimum permits scale to zero; zero maximum disables
that pool. The global and per-pool total caps bound all live pool slots, including preparing or
draining ones. The global idle cap counts slots preparing without a lease, ready slots
and idle slots being retired until deletion is confirmed; it also bounds the sum of idle
minima. Require
`min_idle <= max_total`, total minima within both global caps, and the global idle cap no
larger than the global total cap. A zero global total or idle cap disables prepared idle slots. Existing
class limits and quota checks still apply. Do not expose these settings to submitters.

For a pool with leased or draining capacity B and deduplicated ready-to-dispatch compatible
commands Q (owned and staged, withdrawn on cancellation or cold dispatch),
aim for `min(max_total - B, min_idle + Q)` ready or preparing slots, clamped at zero and
by the global idle and total caps and shared resource admission. Include retiring idle
slots in the global idle count as well; they cannot be allocated. Count preparation in
flight and rate-limit starts. Keep only the
configured idle reserve after the queue clears. Expire excess idle instances after the
idle TTL; replace unused aged instances and roll them across digest changes. A leased
instance is bounded by its command deadline, not killed solely because of the idle TTL
or age limit. Use bounded retries and backoff on failed preparation; if the pool is
unavailable or full, allow the cold path under the same caps. No busy-loop or unbounded
wait on warming. Do not grow beyond the approved resource budget under a burst.

### 5. Verification and evidence

The contents of `docs/verification.md` and the existing kernel profiles remain the
acceptance contract. Reuse only trusted, immutable build outputs whose identity includes
the exact toolchain, source and dependency revisions, and qualified environment digest.
An untrusted process cannot populate the shared image or cache, choose the pool identity,
or see another run's files. A warmed state cannot supply a verdict. The trusted side
collects and checks the same exports, command status and hashes. The existing signer
never enters a verifier pool.

The attestation continues to identify the exact images, environment, commands and
sandbox. Record warm/cold executor selection and the prepared baseline identity as
versioned execution metadata when implemented. Do not include it in the mathematical
claim or change the meaning of old attestations. A fast but incomplete check is not
recorded as verified. If compatibility or isolation cannot be demonstrated, keep the
qualified cold path.

## Measurements and qualification

Measure a fixed sample of small pairs, reductions and full projects from pinned,
public, licensed sources. Cover valid, invalid, duplicate and faulting inputs, several
import profiles, and both warm and cold traffic. Do not use a repeat verdict as a proxy
for an independently checked proof. Use identical kernel policies and inputs in both
paths. Record the machine, image hashes, sample selection, resource limits and concurrency.

Use existing step timing and add bounded-cardinality metrics for:

- ready, preparing, leased and draining slots; queue depth and oldest eligible age;
- dispatch latency, pod scheduling, image preparation, volume and collection time,
  import initialization, elaboration, export, replay and sealing time;
- warm allocation hit rate, cold fallback reason, preparation failures and lease expiry;
- valid, rejected and faulted jobs per hour, CPU seconds, peak RSS and idle capacity cost.

Metrics use the configured pool or step class and outcome as labels; never a run,
project, proof or account identifier. Publish separate end-to-end latency and
warm-dispatch percentiles. The existing queue and fault alerts remain; add alerts on a
sustained ready-slot deficit when there is demand, rejected preparation and cap/lease
invariant violations. Warm utilization and cost should guide the reserved minimum.

Before enabling a new executor, require identical pass/fail/fault classification and
mathematical claim hashes, the same counted kernel outcomes, and reproducible evidence.
Test the allocator under races, duplicate jobs, retries, worker restarts, deletion,
cancellation during staging, late results after ownership expiry, image rollouts, quota
exhaustion, a drained pool and concurrent cold work. Test that the pool
never carries writable state between commands and retains the existing sandbox policy.
Run the existing verifier qualification suite and compare with the cold executor. Do
not trade verification guarantees for latency. Set the benchmark acceptance thresholds before implementing each phase. Start with a
proposed goal of at least 50% lower p95 dispatch and setup latency on warm hits, zero
verdict discrepancies on the fixed sample, and no regression in throughput, fault
rate or cold-queue age at equal resources. These are pilot goals, not measurements.
Report actual end-to-end results, CPU time, cost per completed verification and idle cost before raising the reserved
minimum; keep the cold path if the benefit does not justify the cost.

## Rollout

1. Instrument the cold path and measure it; confirm production quotas and environment
   qualification. This changes no scheduling or billing policy.
2. Prepare the existing images on reserved nodes behind the existing admission policy.
   Use the existing node minimum and maximum controls. Propose an explicit minimum for
   operator approval with measured idle cost. Compare on identical workload.
3. Add and test the bounded shared allocator and single-use adapter disabled by default.
   Start one qualified environment at a low cap, check verdict equivalence in shadow runs,
   then enable it for a limited workload. Preserve the cold path for rollback.
4. Investigate trusted import snapshots only if measurements show import startup is a
   large remaining cost. Qualify the runtime, identity, isolation and restore semantics
   before enabling them. Benchmark against the node-warm path; abandon the experiment if
   it cannot meet the trust contract.

The rollout uses the existing approved node ceiling. Do not enable a new adapter before
qualification or increase the cloud budget to meet a latency goal.

## Precedents

- [GitHub Actions Runner Controller scale sets](https://docs.github.com/en/actions/how-tos/manage-runners/use-actions-runner-controller/deploy-runner-scale-sets):
  an idle minimum separate from an overall maximum, and scale to zero.
- [Kubernetes Pod Priority and Preemption](https://kubernetes.io/docs/concepts/scheduling-eviction/pod-priority-preemption/):
  scheduler reservations and priorities need quota boundaries; queue policy should not
  discard existing verification work to create warm slots.
- [AWS Lambda provisioned concurrency](https://docs.aws.amazon.com/lambda/latest/dg/provisioned-concurrency.html):
  preinitialize a versioned execution environment, measure idle capacity and cold starts.
- [AWS Lambda SnapStart](https://docs.aws.amazon.com/lambda/latest/dg/snapstart.html):
  initialize and snapshot an immutable runtime baseline rather than redoing initialization
  on every invocation. QED requires a clean, single-use instance for untrusted code.
- [Kimina Lean Server technical report](https://arxiv.org/abs/2504.21230):
  caching import contexts and parallel Lean workers reduces repeated import overhead.
  The verification contract for public submissions requires isolation beyond reusing a REPL.

## Consequences

Warm nodes and images can reduce initial latency without changing QED's existing trust
model. They have an idle cost. The disposable pool adds ownership, reconciliation and
resource accounting and will need separate implementation review. Snapshot startup
is optional, and remains disabled until qualified. No speedup is claimed before a
benchmark. The cold path remains supported for unusual environments and fluctuations
in demand.
