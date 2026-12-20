# 0029: A verification waits for room in the cluster

Status: accepted, 7 Dec 2026. Closes #162. The bound on time held outside QED is open in #177.

## Context

A run holds one volume and one pod at a time in the namespace `qed-verify`, whose ResourceQuota
limits claims, pods, memory and CPU (stubbi/cloud `deploy/apps/qed/namespaces.yaml`). On 7 Dec 2026
it allowed 8 claims, and the worker ran with `QED_CLASSES=S=1,M=6,L=1`.

At 14:01 UTC, 90 of 92 batch pairs ended `fault` with `attempts: 5`. Volumes of ended runs still held
the quota, and every attempt was refused with `exceeded quota: qed-verify, requested:
persistentvolumeclaims=1, used: 8, limited: 8`. Between 16:23 and 16:35 UTC the worker rolled. The
old worker's volumes stayed until the reaper's ten-minute grace ran out, and 76 pairs faulted on the
same refusal, one more with a lost lease. The cluster had said "not now" each time, and QED counted
it as a failed attempt.

Five review rounds on #167 shaped the rest. One design counted the time a room of zero kept a job
back, while no QED verify job ran, toward the job's limit. Round 5 measured it on a backlog of
100,000 queued jobs. In two tests it failed 74,628 and 68,583 jobs of QED's own backlog, and one
pass took 42 to 43 s at 1,000 holds.

## Decision

1. A refusal for room is no attempt. A 403 `exceeded quota`, a `FailedCreate` quota event for the
   Job's ten-minute startup margin, and a pod unschedulable for room past that margin are `NoRoom`.
   The run stops, records no attestation, and its job is queued again with its attempts unchanged,
   after 30 s doubling to 5 minutes.
2. A wait is bounded by refused time only: each refused step's own wait and each backoff. Time
   queued behind other jobs never counts. If the next backoff would reach or exceed
   `QED_ROOM_WAIT_SECS` (six hours), the job ends `failed` and its candidate `fault` without
   charging that backoff. A refused job may end up to five minutes before the limit.
3. The worker leases a verify job only while the quotas leave room for its run, across all
   workers, under an advisory lock.
4. A stopping worker puts back the jobs it holds with no attempt used and deletes their runs'
   objects. The reaper removes what ended runs left at once.
5. While the quotas leave room for no run, the room loop keeps its latest reading in one row per
   cost class (`room_readings`). The batch status shows it on the ready verify jobs of the class,
   read at request time. Nothing is written to a job.
6. No job ends for time a room of zero kept it back. When no QED verify job runs, something else
   holds the room, and `QedVerificationRoomHeldOutsideQed` alerts an operator after 15 minutes.
   An automatic bound waits for a design that counts a hold only against the jobs it kept back,
   at a cost that does not grow with the hold history (#177).

## Consequences

- A full quota delays verifications and fails none of them. The batch status says why an item
  waits and since when.
- A room held outside QED, such as stuck volumes or pods of other kinds, keeps verify jobs queued
  until an operator acts. The alert names what to check first: volumes left behind, pods of other
  kinds, the quota.
- The worker needs `list` on `resourcequotas` in `qed-verify`. Verification waits for the first
  successful reading, so a worker joining a release cannot assume all the room is free. If
  readings later fail for a minute, only `QED_MAX_RUNS` limits the room. Refusals use no attempt.
- The room loop writes a few rows every ten seconds, whatever the length of the queue.
