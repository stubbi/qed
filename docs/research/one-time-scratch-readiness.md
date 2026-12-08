# A one-time blank scratch readiness trial

Status: held research, 8 Dec 2026. Based on QED 5684554 and Cloud's
qed-verify admission and resource policy. This proposal authorizes no
deployment, extra quota, standing idle slot, provider operation or spend.

## Evidence

Three clean 7e0abf8 runs of the exact source-qualified pair took 130.218,
139.984 and 148.770 seconds of execution; accepted-to-finished intervals
were 132.107, 140.065 and 149.485 seconds. The recorded PVC API create intervals were
13, 10 and 11 ms. The initial preparation collector Job intervals were
27.915, 25.148 and 24.158 seconds, with rounded container work of zero
seconds and Pod start-to-container-start intervals of 22, 19 and 18
seconds. Each run then used four or five further collectors, with
individual Job intervals from 2.304 to 10.915 seconds. These intervals
overlap; they are not an additive critical path. Start-to-container-start
includes image, mount and sandbox preparation. It is not an isolated
measure of CSI attachment.

The initial preparation alone exceeds a 10–15 second target. A holder
may move that setup into a preparation window, but adds a Job and may
not save setup-inclusive time. A trial must measure this rather than
subtract the observed startup interval from the current result.

## Manifest feasibility, within existing policy

The current namespaced worker Role permits create/get/list/watch/delete
of Jobs and PVCs, get/list/watch of Pods and get of Pod logs. It cannot
create a Pod directly, execute in a Pod, access Nodes, PVs or
VolumeAttachments, or delete an orphan Pod. Use one trusted Job with
the existing warm step label, separate from the named verifier/library
warm DaemonSets. The admission policy permits that label, the exact
pinned verifier image, gvisor-qed, qed-verify priority, the existing
pool selector and toleration, no token/secrets, and the run's PVC.
The existing default deny gives this holder no network. Do not use
the collector's network label. Use the same restricted Pod and
container security settings. These constraints do not require wider
RBAC or a new admission exception.

The holder mounts only its own newly allocated ReadWriteOnce 20 GiB
claim, read-only, and a private bounded emptyDir if needed. A new
trusted, pinned blank-check command must establish an empty run
filesystem under an explicit filesystem-metadata policy (do not
assume the root lacks CSI-created metadata), then expose a narrow
ready condition and wait for termination with a bounded deadline.
It contains no submitted bytes, arbitrary commands, transfer URLs,
control credential or bucket access. A Pod being Running alone is
not a blank check. Qualify the exact command, same-node read-only
holder with a read-write collector mount, fsGroup behavior and
actual CSI readiness before using it. A holder must never be
classified as a globally warm library or verifier candidate.

The holder consumes one of the run's existing six Pod slots and
part of its 20 GiB memory and CPU budget. Do not count the extra
Pod as unreserved quota headroom; account for its Job count too.
For example a 512 MiB, 250m holder leaves at most five Pods and
19.5 GiB of step requests. While the holder lives, admit only
the necessary initial collector and main Job within this budget.
Do not reduce required kernel resources or run two 10 GiB steps
under that remaining memory budget. Restore the ordinary step
budget only after the holder's authoritative drain. Keep the
existing quota, current one-to-four-node pool and run admission.
Use the same claim for the run, never an extra idle claim.

## Lifecycle prerequisite

Current worker volume creation accepts a name conflict and returns
no PVC UID. The Job execution helper waits for the Job to finish,
then requests Background deletion. Node lookup uses the Job-name
label rather than exact owned Pod UID. The run's finish and reaper
request deletion, not confirmed drain. The job heartbeat may
notice lease loss while external requests are still in flight.
Its final verdict fence is not a fence on Kubernetes requests.

Consequently this trial must remain held until the durable grant
and writer-closure requirements of ADR 0040 are implemented and
qualified. The current RBAC is sufficient for ordinary exact
namespaced readback when healthy, but not proof of submission
closure or an ability to force-delete orphan Pods.

The proposed first adapter sequence:

1. After fair whole-run admission, create a unique never-reused run
   allocation and immutable PVC/holder create grants under the active
   fenced writer. Persist them before any create or staging authority.
   Do not adopt an occupied name or retry an ambiguous request with
   a different grant. Establish exact PVC UID, Bound status, claim
   identity, Job UID and sole compatible controller-owned Pod UID.
2. Wait within the existing bounded resource and startup budgets for
   the exact holder's trusted blank-ready condition and actual node.
   Keep the holder's placement guard and resource reservation. No
   run source or export bytes are staged before blank readiness.
3. In the same already-admitted run, release the ordinary initial
   staging and fresh main step. Use their existing exact mounts and
   required node while the holder is live. Verify actual Job and
   owned Pod identity and same claim and node. A main container's
   observed start, including an already completed quick Job, confirms
   its mount; a requested constraint does not.
4. Request foreground deletion of the holder only after this handoff.
   Keep the holder's grant and budgets until create authority is
   conclusively closed and the exact Job and every dependent Pod
   are absent. Release the temporary placement guard and resume
   ordinary matched step coordination. All verification operations
   still have separate fresh network-denied gVisor sandboxes, with
   unchanged path claims and byte checks; the holder never performs
   proof work and never changes a verdict.
5. On cancellation, lost writer, node, deadline or incomplete readback,
   fault or defer the whole attempt and hold reservations until
   authoritative drain. Never fall back to a different claim or
   silently dispatch while holder/PVC identity is uncertain.
   Absence at one read, a 404, accepted deletion and elapsed lease
   are insufficient. Close and drain every operation and claim
   before capacity is reused.

## Experiment

Use one authorized exact fixture and one existing admitted run slot.
A bounded research release barrier permits preparing that run before
releasing the already-accepted input to the ordinary proof pipeline.
This does not simulate a user request received after an idle slot
was preallocated. Report both admission-to-seal including preparation
and release-to-seal ready tail, with the preparation interval and
occupancy separately. An actual receipt-after-ready service needs a
separate capacity and spend decision. No standing pool is authorized.

Record monotonic intervals for admission, create request, Bound
readback, holder scheduling, blank readiness, release, first
collector/main start, confirmed holder drain and result seal. Include
same-release ordinary baseline, every required check and export
hash, PVC/Pod/Job occupancy, failed transitions and missing
readbacks. Neither the current Role nor these intervals directly
measure host CSI internals.

Before any live trial, require exact fixture-only operator scope,
default off, durable writer/grant integration, resource accounting
and race tests, confirmed ordinary lifecycle and cancellation/restart
behavior against isolated Postgres and fake cluster, actual admission
render and same-node CSI qualification, then two clean reviews. Do
not claim a ready-tail measurement as setup-inclusive latency or a
10–15 second complete verification. Further collector and Job
startup remain separate bottlenecks.
