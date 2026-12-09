# Keep a selected run's first placement hint (held research)

Status: held. No worker dispatch or configuration change. No new resources,
permissions, node pool changes or verification decisions.

## Observation

The first-placement spread trial selects only the three exact prepared pair
fingerprints (ADR 0041). The first collector's hard inter-Pod anti-affinity
can disappear before the next Job of that run receives a node.

In the 8 Dec 2026 ON-trial snapshots, from 15:39:03 to 15:40:42 UTC, there
was one node visible and every assigned verification Pod in the samples
had the same node name. At 15:39:33 the two pending selected Pods triggered
the existing autoscaler to request three nodes, within its maximum of four.
Three nodes were visible at 15:40:56. By 15:41:24, assigned Pods in the
snapshot had two distinct node names. This is partial placement evidence,
not a finished throughput or node-exclusivity result. The actual ON wave
and repeat controls must finish before a new trial is considered.

The first rule is useful for triggering scale-up. Its effect does not
span gaps where a run has no matching Pod. Adding more copies of the
Pod rule would not establish an active run's historical placement as a
scheduler constraint.

## Narrow trial

An in-process first-placement intent is a scheduling hint, not a durable
reservation. Use a separate exact allowlist, default off, with the same
maximum of three exact environment/library/pair fingerprints. No global
flag or submission input. Fix the selected policy for the whole run.
The initial experiment should replace, rather than silently combine
with, the prior first-spread rule. Keep other flags independent.

Serialize only selected first unknown Job submissions in one live
worker process. Acquire the FIFO gate immediately before the first
dispatch, after existing memory, path and placement waits. Prestage
and main Jobs use the same one-first-attempt state. Choose the gate's
absolute bound before waiting and never reset it on retry or readback.
Qualification must choose that bound using the observed actual scale-up
latency and the existing startup and absolute retry budgets. No hold
on an unselected run or a subsequent Job of a selected run.

While the gate is held, take a snapshot of exact known assignments
of other active selected runs. Add a required node field constraint
`metadata.name NotIn`, one singleton requirement per distinct node.
Append each requirement to every existing nonempty required node term.
Terms are ORed, so appending just one new term would not constrain all
placements. Keep empty terms empty (they match no nodes). If no existing
required selector exists, create one term containing the exclusions.
Keep pool selector, warm and historical preferences, tolerations,
priority, memory, mounts, limits and all other scheduling constraints.
Apply only when the run's first dispatch is free and unknown. Never
overwrite an existing live same-run node requirement.

The gate opens on exact first assigned Pod observation, even while that
Pod is running. Keep its last exact node hint in process while that run
remains active, including gaps between Jobs. Before a later free
placement, invalidate that peer hint until an exact fresh readback.
The later Job keeps ordinary preferences/requirements and does not
take the first gate. The latest matching observation may refresh the
hint; old delayed observations cannot overwrite it. A generated first
Job's selector is not changed after dispatch, even if a peer moves.
An unknown active peer is not an idle peer. The selected first Job may
exclude the known subset only; record the unknown peer count as such.
No outcome establishes exclusivity or a claim to a node.

The initial gate must be bounded, including time spent waiting before
submission. At expiration or ambiguous first create/readback, stop
using the trial hints in this worker epoch. Untouched or later Jobs
continue on the ordinary route; do not resubmit the uncertain Job,
remove an already submitted constraint, or change an existing deadline.
A pending Job may cause natural scale-up. An existing verified typed
NoRoom or ordinary sandbox fault remains possible. The experimental
gate must not invent a verification result or an arbitrary scheduler
reason. A selected-only gate wait that ends before submission is
reported separately from a scheduler refusal.

The process-local map is removed when the local run finishes cleanup.
It is neither object-drain evidence nor a fence. A worker restart does
not restore hints, infer absent peers, or adopt an outstanding Job by
name. Any resumed trial needs a new qualified scope. Unknown outcomes
and degraded epochs cannot be counted as complete trial evidence.

## Required adapter work

At worker 5684554, `Cluster::node_of` and `run_job`'s terminal node
readback use `the_pod`, which lists by Job-name label and selects the
first result. The authoritative Job create response is available inside
`KubeCluster::run_job`, but not to the caller awaiting the node. The
exact generated first anti-affinity readback used for its own NoRoom
classification does not supply authoritative node identity to the
placement adapter.

Before connecting the held model, carry the exact Job create response
and submitted immutable identity into the first-assignment observation.
Validate namespace, run label, generated constraint, Job name and
nonempty Job UID. Accept at most one exact, complete owned Pod readback:
same namespace/run label, matching controller Job name and UID, nonempty
distinct Pod UID, and nonempty assigned node. Missing, changed,
ambiguous or multiply-owned identity is unavailable. Do not infer a
node from an observation of another Job or select a prefix of a list.
Bound read calls, recheck the absolute submission deadline, and read
a short-lived Pod before deletion. Invalidate a disputed hint, including
late conflicting evidence, rather than fabricating a current placement.

The held `kube/exact_readback.rs` primitive is compiled only in tests. It
takes the trusted expected namespace, Job name and exact QED label set
with the API-created Job receipt. It remembers that Job UID and complete
API-returned JobSpec. It reads the exact named Job before and after one
bounded consistent namespace Pod list. The list has a maximum of 64
items. Missing version, continuation, nonzero remaining count, duplicate
identity or inconsistent namespace makes it unavailable. No selector
prefix or continued page establishes a sole Pod. Exactly one relevant
Pod must have one controller reference to the expected Job name and UID,
a distinct nonempty Pod UID, and exact expected labels. An unassigned Pod,
absent Job/Pod, ambiguous read, API error and timeout are distinct.
The total observation is bounded by the smaller of two seconds and
the caller's remaining budget; a zero budget makes no request.

The helper checks the current JobSpec against the API create response.
It does not establish that every API-defaulted field matches the original
intended JobSpec. Admission-normalization checks remain an integration
prerequisite. Nor does it bind a subsequent Pod status or log request to
the observed UID. That needs separate exact readback at the relevant
boundary, including the expected container and immutable admitted spec.
A successful observation is historical as of the list, not a live lock,
drain proof, artifact authorization or verdict. An absent observation is
not proof of namespace absence or closure. No raw identities or Job specs
should be recorded in sealed evidence. Existing Role get/list permissions
suffice. Measure the three additional reads before any trial calls it.
The 64-item limit and two-second budget do not independently limit HTTP
response bytes. Before runtime use, set and enforce a response-byte cap
before kube deserializes the body. The typed kube ObjectList also decodes
`items: null` as an empty vector. A stronger exact empty-list observation
for transport or reconciliation must first validate the raw list shape,
including that `items` is a present JSON array. This prototype never treats
its absent result as closure or artifact authority.

The adapter must not hold a run's path or placement mutex while waiting
for another run to finish. The selected gate holder needs no lock owned
by a waiting peer. Release or abandon the gate on cancellation,
create error, observation fault and run finish. Existing worker
admission and Job startup/retry bounds remain the ultimate limit.
If exact readback or this lock ordering is not implementable, keep
the prototype disconnected. No new node API or permissions are needed
for the proposed observations.

For the first trial, reuse the exact, independently reviewed OR-term
conjunction approach from the held #209 placement helper. Do not copy
the durable allocator's reservation or grant semantics into a memory
map. The proposed ADR 0040 and #209 require writer fencing, immutable
Job grants, authoritative full drain and restart reconciliation before
a run-level reservation may be called exclusive. None of those
requirements is met by this hint.

## Qualification

Keep the prototype held until the current spread-ON wave and matched
unselected control finish. Record matched same-release isolated and
concurrent fresh sealed runs under the existing prior flags. Then use
only a separately reviewed exact allowlist, one bounded selected first
gate, and no quota, capacity or billing changes. Compare execution and
total latency against matched isolated medians and serial throughput,
including gate waits. Keep the existing sustained gates (at least
1.8 times serial throughput and per-key total and execution slowdown
at most 1.5 times), repeated samples, restart and fault counts.

Ordinary fixtures must cover FIFO first order, expiry before and after
dispatch, exact identity, duplicate or missing reads, short-lived Job
readback, concurrent same-run steps, unknown later assignment, late
observation, cleanup, restart and unselected isolation. Test that
all existing selector OR terms keep their semantics and that each
exclusion is a singleton field requirement. A scheduler simulation
does not establish actual autoscaler support for node-field exclusion;
measure natural pending placement and scale-up with existing capacity.
Record only bounded aggregate counts and timings in sealed evidence,
never node names or raw run/Pod/Job identifiers. All counted checks,
fresh sandbox lifecycle and immutable dependency policy are unchanged.
