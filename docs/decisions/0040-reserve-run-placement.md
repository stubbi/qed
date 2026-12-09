# 0040: Reserve placement for active runs

Status: proposed, 8 Dec 2026.

## Context

The 8 Dec 2026 production cohort
`canary-1ff127-warm-placement-cohort-20261208T094305Z` passed all three
verifications with no restart. All reused the challenge build. The three
runs took 340.266, 353.442 and 600.209 seconds. The cohort took 600.287 seconds,
or 17.99 completed runs per hour. Only the first pair is known to match the
121-second GitHub comparison. Its solution export waited 119 seconds between
Pod creation and scheduling, and its module check waited 160 seconds.
Another pair's solution build waited 129 seconds for scheduling. The first
placement observed one warm candidate and selected it. Overlap was unknown.

Later single-submission samples on 7e0abf8 took 130.218 seconds without early
reader seeding and 139.984 seconds with it. Both passed the exact pair.
These are close to the GitHub reference. The cohort is from an older release
and is not a controlled concurrency comparison with these samples.

A subsequent matched comparison on 7e0abf8 and Cloud cf8dd107 used
three distinct prepared workloads under the same pinned versions, flags
and resources. The isolated A samples took 139.984 and 148.770 seconds;
B and C each have one isolated sample. All reused the challenge build.
Only A has the source-qualified GitHub comparison.

| Workload | Isolated execution median (s) | Concurrent execution (s) | Slowdown |
| --- | ---: | ---: | ---: |
| A | 144.377 | 304.989 | 2.112× |
| B | 199.197 | 744.208 | 3.736× |
| C | 118.588 | 453.201 | 3.822× |

The three-run cohort `canary-scale-three-a-20261208T124838Z` passed all
three without restart. Its makespan was 745.401 seconds (14.49 completed
runs per hour), compared with a matched serial total wall time of
465.144 seconds (23.22 per hour). The concurrent throughput was 0.624
times serial throughput. The wall totals include time outside the
execution intervals in the table. A waited 167 seconds for scheduling
its module check and 159 seconds for scheduling its export. B waited
138 seconds for scheduling its build. The warm overlap observation
was unknown. The earlier contention hypothesis is stronger under this
same-release comparison; node colocation is still unconfirmed.

The Lean pool in Cloud has a minimum of one and a maximum of four nodes.
The worker currently admits three whole runs under the namespace quota.
Each run has a 20 GiB memory budget and its own ReadWriteOnce volume.
A node has about 22.3 GiB allocatable memory. The first collector requests
512 MiB and 250 millicores. The scheduler can place several such collectors
on one node. A run's later simultaneous steps require the same node as its
live steps. The existing placement hint (ADR 0036) is soft, and even its
warmth observation cannot measure free memory.

Multiple runs may therefore bind their volumes on one warm node, competing
for memory while other nodes are idle or added by the autoscaler. This is a
hypothesis. The measured scheduling waits do not establish node colocation.
Before changing placement, record actual assigned-node overlap across each
run, including gaps between Jobs and draining runs, with the existing
namespaced Job and Pod reads. Record incomplete observations as unknown.
Keep node identities internal. The number of warm candidates is not the
number of nodes. The aggregate assignment observation draft (#204)
would add worker-local early and terminal readback counts to main and
collector Job timing without changing placement. It does not establish
a complete namespace census or completed PVC drain. It is the first
evidence step before any reservation implementation.

## Proposed trial

Keep current behavior by default. If the assignment measurements establish
contention between runs on a node, test one active run reservation per node.
The reservation belongs to the trusted run lifecycle, including collectors,
parallel steps and retries, rather than to each Pod.

- Under the current singleton worker and Recreate deployment, serialize
  only the initial placement of runs whose node is unknown. Use a fair
  bounded gate in the existing run admission order. Do not hold a volume
  lock or mint staging URLs while waiting for this gate.
- Require the first Job to exclude every currently reserved or draining
  node by node-name affinity. Each exclusion is a singleton
  `metadata.name NotIn` match field, combined with AND in each required
  selector term. Retain all existing required selectors and tolerations.
  Prefer eligible warm nodes as before. Let the ordinary scheduler and
  autoscaler place the Job; do not set `nodeName`. Confirm that the deployed
  autoscaler can scale from this unschedulable request.
- Release the initial-placement gate as soon as trusted readback of the
  exact Job and its owned Pod establishes the assigned node, including
  Jobs that finish quickly. Hold the reservation across zero-live-Pod gaps.
  Subsequent Jobs require the reserved node and do not wait on the global
  gate. Retain per-run step and memory coordination.
- If an assigned node cannot accommodate a run, stop after the existing
  bounded startup or run deadline. A confirmed capacity refusal on the
  generated reservation affinity is typed `NoRoom` under ADR 0029.
  Admission, image and configuration faults remain faults. Requeue the
  complete run after drain; emit no verdict or partial acceptance from the
  abandoned attempt. Recheck all existing absolute deadlines before actual
  submission after a placement wait.

A reservation lasts until trusted readback confirms that its Jobs and Pods
can no longer execute and its scratch PVC has been removed. Asking the API
to delete a Job or volume is insufficient. Cancellation before assignment,
an ambiguous API response and an unknown pending Job retain the initial gate
until assignment or drain is established. Reconcile with bounded retries and
an alert on stuck cleanup. Known assignments can drain independently.
If the worker restarts, reconstruct or conservatively drain the old runs
from namespaced objects and lease state before making new assignments.
Uncertain assignments prevent reuse. Before enabling even the initial trial,
establish that the singleton lifecycle fences stale writers and reconciles
reservations on restart. If it cannot, require durable fenced reservations
in Postgres first. An unresolved restart or ownership ambiguity blocks new
reservations and unsafe placement until reconciliation; it cannot silently
fall back to ordinary scheduling.

Use a separate default-off, trusted placement-only allowlist of at most
three distinct exact tuples: environment ID, admitted library image digest
and sealed pair input fingerprint. Validate the configuration on startup;
reject malformed or duplicate entries. Select only after matching the
trusted resolved identities. This setting neither requires nor activates
shared replay, lower replay memory, the wire codec or any other canary.
Their existing exact selectors and defaults remain independent. Repeated
submissions of one pair may test scheduling, but do not qualify three
distinct workloads.

First qualify a controlled cohort in which all admitted runs participate.
An unselected run can still land on a reserved node, so mixed traffic
cannot claim exclusivity. Do not make the trial displace or indefinitely
hold unselected work. Defer the isolated trial if there is mixed active
work; mark any subsequent mixed cohort as such. A production guarantee
requires every admitted run in the pool to honor the reservations.
Preserve the fair class queue, namespace quota and maximum room wait.
Do not increase admitted concurrency merely because a node is available.

No new anchor Pods, inflated collector requests, Node RBAC, host mounts,
node agent, persistent service or changes to gVisor isolation are required.
Keep the approved autoscaler minimum of one and maximum of four. Pending
first Jobs supply scale-up demand. A cold pool may need successive scale-ups
because unknown assignments are serialized. Measure that delay separately.
Raising the minimum would incur continuing idle-node cost and requires
separate approval. If the current cap is exhausted, verification waits.

A simpler alternative is backpressure: reduce concurrent admissions when
fewer distinct usable placements are observed. This avoids some contention,
but counting ready warm nodes alone would admit only one run in a cold pool
and could suppress scale-up demand. It is a conservative temporary choice
if reservations cannot yet be made reliable, not a throughput improvement
by itself. Concurrent unknown assignments are a later option only if
serial scale-up dominates: they would need separately qualified anti-affinity,
atomic reservation readback and safe collision drain before dispatch.

## Qualification

Test concurrent first placements, fast Job completion, missing or conflicting
readback, and reservations across idle gaps. Test one-step runs and parallel
retries, cancellation before assignment, lost nodes, elapsed deadlines and
failed or delayed deletion. Test restart with orphan Jobs, pending Pods and
stale leases, including failure to establish fencing. No queued run may
acquire an overlapping reservation on ambiguous readback. Test zero,
one and three allowlist entries, reject duplicates and malformed entries,
and test mismatches of each identity. Test mixed traffic, FIFO progress,
unchanged unselected and default-off behavior, independence from other
canary settings, and unchanged resource and proof checks.

Measure repeated isolated runs and three-run cohorts of three distinct
exact pair keys on the same release. Match each key's admitted images,
flags, limits and warmed challenge between serial and concurrent samples.
Compare before and after on ready nodes and during natural scale-up to
new or unwarmed nodes. Do not force image or page-cache eviction.
Record queue wait, assignment, scheduling, mount and container intervals,
scale-up time, cohort wall time, completed runs per hour, median and maximum
run latency. Keep failed attempts and unavailable measurements in the
record. Require identical required check results, hashes and evidence
coverage, no new capacity or permission, no starvation, and confirmed
distinct reservations for the selected cohort.

The initial warm-cohort qualification goal is at least 1.5 times the
measured same-release concurrent baseline throughput, with each run time
at most twice its matched isolated median. For sustained scaling, aim for
at least 1.8 times the measured serial throughput of the same three
workloads. Against the current serial baseline, that means a cohort
makespan of at most 258 seconds. Across repeated cohorts, aim for each
key's maximum and 95th-percentile latency at most 1.5 times its isolated
median (approximately 216.566, 298.796 and 177.882 seconds for A, B and C
on the current samples). Report sample
counts and maximums; a small initial cohort cannot establish a percentile.
Report the cold-cohort cost separately. Do not widen the trial without
meeting the measured initial goals and reviewing the cold scale-up,
cleanup and mixed-traffic results. Roll back by removing the
trusted switch and draining reservations from the previous configuration.
This proposal changes no live resource or authorization and makes no
claim of a single-run speedup.
