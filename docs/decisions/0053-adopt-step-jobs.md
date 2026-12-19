# 0053: The next worker adopts the step Jobs of a run its predecessor left

Status: proposed, 19 Dec 2026. Amends ADR 0029, decision 4 (a stopping worker deletes its runs'
objects), and ADR 0048, decision 4 (a root cut off by a stop starts again). Builds on ADR 0024
(steps as a graph) and stubbi/qed#310, #312 and #315 (interruptions use no attempt, and a stop
is bounded). Touches the trust boundary (decisions 4, 5 and 6) and needs a second reviewer.

## Context

The worker runs a run's pipeline in its own process, on a work directory of its own, and each
step that runs a command is a Job in `qed-verify` on the run's volume (`docs/verification.md`,
"Kubernetes"). A `collect` Job copies the step's inputs onto the volume before it and its outputs
back after it, through the staging bucket. The worker keeps what it knows of the run (what the
volume holds, the step results, the files it copied back) in memory and in that work directory.

When the worker stops, all of that goes:

- Told to stop (a release, SIGTERM), it waits `QED_SHUTDOWN_GRACE_SECS` (25 s), puts its jobs back
  without using an attempt, abandons their runs and deletes their Jobs and volumes
  (`app::shut_down`).
- Killed (out of memory, a failed liveness probe, a node that went away), its leases run out, the
  next worker's housekeeping abandons the runs (`jobs::release_expired`) and the reaper deletes
  their Jobs and volumes.

Either way the next run of the job starts from its first step. The Deployment uses `Recreate`,
so every release restarts the worker, and so does a change of the verifier pin, which the worker
reads as `QED_VERIFY_IMAGE`.

What that costs, from stubbi/cloud's history and the public status endpoint:

| | |
| --- | --- |
| Pin changes that restarted the worker, 4 to 19 Dec 2026 | 131 |
| Of those, ones that moved the verifier pin | 64 |
| Of those, ones that moved only the worker | 67 |
| Same, 13 to 19 Dec 2026 | 32, of which 21 moved the verifier pin |
| Worker processes from 23:22 on 18 Dec to 10:08 on 19 Dec | 20 (3 releases, the rest restarts) |
| A pair run | 10 to 20 minutes |
| A library replay root | up to an hour |
| Runs at once in production | about 3 (quota 81Gi, `QED_RUN_MEMORY` 20Gi); the replay keeps one |
| Verifications recorded since 15 Dec 13:23 UTC | 0, with 7,937 verify jobs queued |

At a restart every 33 minutes, a 15-minute pair is cut off with probability
`1 - exp(-15/33) = 0.37`, a 50-minute root with probability 0.78. Each cut-off run is lost whole.

What a stopped run leaves is enough to go on from:

- its volume, with every file its steps wrote;
- the step Jobs still running, which go on to their own deadline whether a worker watches them or
  not, and the finished ones whose result the worker had not read yet, with their pods and logs;
- every archive the worker copied back, in the staging bucket under `tmp/runs/<run>/` until the
  run ends (the bucket expires objects after 7 days).

It lacks the worker's own record of which Job ran which step on which inputs, and what each
finished step's result and outputs were.

## Decision

1. **A stopped run is suspended.** When its worker is told to stop, or its lease
   runs out, a run whose job is not in a pair group goes to the new state `suspended`, with
   `suspended_at`, instead of `abandoned`. Its Jobs, volume and staged files stay. Its job goes
   back as before: queued at once, no attempt used, one interruption counted
   (`jobs::release_held`, `jobs::release_expired`). The job also names the run
   (`jobs.resume_run`), and the job loops claim such jobs before any other ready job of their
   classes, so that the room the suspended run holds goes back to it: before interactive checks
   (stubbi/qed#319) and on batch work's turn too, but only within the verify budget or the room
   budget, as any verify job. With runs held for checks (`QED_INTERACTIVE_RESERVED_RUNS`, ADR
   0055), a resumed check may take any run within that budget, and a resumed batch run only batch
   work's part of it: it counts as batch work, so a held run stays free for a check a person
   waits for. A job that resumes a run never leads or joins a pair group. The
   reaper and the room count a suspended run as running. An expiry that uses an attempt (the job
   has used its interruptions) abandons the run instead: each attempt is a run of its own (ADR
   0025, decision 4). With `QED_ADOPT_SECS=0` nothing changes from today.

2. **The worker that claims the job takes the run up.** The job's lease is renewed, and the run
   fenced by it (decision 10), from the claim on, before the run is taken up: taking it up may
   wait for Jobs to go. Then one transaction
   (`runs::take_up`) locks the job under its claim, renews its lease, clears `jobs.resume_run`
   and makes the run `running` again under the same id
   when it is the job's, suspended less than `QED_ADOPT_SECS` (1800 s by default) ago, and under
   the environment the job chooses now. It counts the resume (`runs.resumes`) and clears the run's
   live record (`run_steps`, `run_log_chunks`). A run it does not take up (the window passed,
   another environment, inputs that changed, a job that ended before its run) is abandoned, and
   the job gets a new run, as today. So is a run whose Jobs cannot be listed (decision 3).
   Housekeeping abandons a suspended run whose window passed or whose job no longer names it; the
   reaper then deletes its objects. The pipeline runs from its first step, in a work directory
   that starts empty.

3. **Finding the run's Jobs.** Before the pipeline starts, the executor lists the Jobs labelled
   `qed.so/run=<run id>` in `qed-verify` with their pods. A pod counts as a Job's only when the
   Job owns it by UID (its controller `ownerReference`), and the Job is followed later only under
   that UID. It deletes, and waits until they are gone, every `collect` Job and every step Job
   without an identity that checks (decision 4) or whose pod has no node: a copy and a pod that
   never started are cheap to make again, and a half-done copy must not run beside a new one. The
   other step Jobs, running or ended, are the run's orphans. What an orphan reads and writes on the
   volume comes from its spec's mounts, and it holds those paths from then on (decision 8). A
   running orphan holds its share of the run's memory (`qed.so/reservation`) and counts as a live
   pod of the run, so the run's new Jobs go to its node, where the volume is attached. An orphan
   the run's memory has no room for, or on another node than the others, is deleted. A step that
   waits for memory an orphan holds asks every 10 seconds whether the orphan ended.

4. **A Job says what it ran on.** Each step Job carries annotations written by the worker that
   made it: `qed.so/identity`, `qed.so/inputs-sha256` and `qed.so/reservation`. Its step's number
   is in its name.

   - The inputs digest is the SHA-256 of the canonical JSON (RFC 8785) of every item under each
     path the step mounts, as the run directory holds it while the step holds its paths, which is
     what the worker copies onto the volume: for each relative path, a directory, a file with its
     size, its executable bit and the SHA-256 of its bytes, or a link with its target
     (`transfer::Item`).
   - The identity is the SHA-256 of the canonical JSON of `qed.step-job/v2`: the Job's spec as
     the API server stores it, and the inputs digest. What the server adds and what is not the
     step's is taken out first, as strict dependency readback does (`normalize_job`): the defaults
     the server fills in, the selector and the labels it generates from the Job's name and UID,
     the placement (a node affinity by node name only), the time to live, and the step's own
     directory (`.qed/steps/<n>`), numbered 0. The spec names the run in its labels and volume, the
     verifier image and the environment image by digest, the command, its environment, its working
     directory, every mount and whether it is read-only, the memory and CPU it requests and may
     use, the runtime class and the pod's deadline.

   A worker that takes a run up computes each listed Job's identity again from the Job's own spec
   and its inputs annotation, and treats the Job as an orphan only when that equals its identity
   annotation: an annotation that names another spec than the Job's makes it a Job to delete. It
   then computes the identity of each attempt its own pipeline asks for, from its own run
   directory, and takes an earlier result for that attempt only when the identities are equal. A
   step whose command, image, limits, memory or input bytes differ in any way gets no earlier
   result. The inputs digest and the reservation stay annotations, as nothing in the spec gives
   them: step pods and `collect` pods have no service account token, and the worker's Role is the
   only one that makes or changes Jobs in `qed-verify`, so no pod can write them. The worker reads
   the spec with the Kubernetes model of the cluster's version (1.33), so the listing keeps every
   field the server stores.

5. **An ended attempt is journaled before its Job goes.** When a step attempt's Job has ended
   without a sandbox error, its outputs, if it writes any, are copied back and checked, and its log
   is at most 16 MiB, the worker records the attempt in `run_step_journal`: the run, the identity,
   how its pod ended as the API server reported it (the pod's reason and its container's state,
   as given), what the worker measured (its wall time, whether the log stream ended and whether it
   took the log for whole), the attempt's timing, the SHA-256 and length of its log, and the name, paths and checked
   index of its copy back. The log's bytes go to the staging bucket at
   `tmp/runs/<run>/journal/<identity>.log`; the archive is already there. Then the worker deletes the step's
   Job, and the run goes on past the step only once the deletion succeeded. A worker that meets the
   same identity takes the attempt from the journal: it reads the log and the archive from the
   bucket and checks each against what the journal names before it changes anything, then unpacks
   the archive into its run directory, as the copy back did, and sends the log to the step. It
   reads how the pod ended with its own code, as it reads a pod of its own (`outcome_of`), so a
   change in that reading between the two workers' builds applies to the journaled attempt too.
   No Job runs. When either does not check out, the attempt runs again. An attempt that is not
   journaled runs again, and so does one journaled in an earlier format
   (`qed.step-journal/v1`).

6. **A result that ended while no worker ran** is read from its Job. Step Jobs stay until their
   attempt is journaled, and an ended step Job lives `QED_ADOPT_SECS` plus 10 minutes
   (`ttlSecondsAfterFinished`, 600 s before). For an orphan whose identity matches, the worker
   follows its pod as it follows a Job of its own, and the exit code comes from the pod's status.
   It follows the Job of the UID it listed, and only a pod that Job owns: one made since under the
   same name is another Job.
   The API serves a log from its latest retained file, so a Job followed late may have lost the
   start of its log, and three kinds of steps read their log to tell a fault from a rejection
   when they fail. A followed attempt is therefore used only when it exited 0. The worker then
   copies back the outputs with a new `collect` Job, sends the log to the step, journals the
   attempt and deletes the Job. Any other end, or a Job that cannot be followed, deletes it and the
   attempt runs again on paths copied anew. The orphan was the last to write its paths: the
   earlier worker held them until it stopped (ADR 0024, decision 6), it deleted each Job before
   its run went on (decision 5), and the adopting worker deletes an orphan before anything else
   copies onto a path it uses (decision 8).

7. **What the volume holds is learnt again.** The adopting worker knows nothing of the volume at
   first. A copy onto a path it does not know yet first removes what is there (the archive lists
   the path as removed before its items), so that the path holds exactly what the run directory
   holds; the paths of an adopted step's inputs and outputs are known once the step is adopted.
   The pair's shared copy-ins (ADR 0037, `Prestage`) are skipped on a run taken up, and each step
   copies its own inputs. Each worker that takes a run up numbers its Jobs and staged files from a
   base of its own (the resume count times 1,000,000), so no new name meets an old one.

8. **Orphans in the way go.** Before a step that takes no earlier result copies onto the volume or
   makes its Job, the worker deletes, and waits until they are gone, the orphans whose paths
   conflict with the step's: an orphan that writes a path the step reads or writes, or reads a
   path the step writes. A step's inputs come from the steps before it, so such an orphan could
   only be adopted by a step whose inputs that step is about to change. An orphan that only reads
   what the step reads stays, and may still be followed by its own step. It holds what it reads
   (`places::Steps`) from the take-up until a step follows it to its end or it is deleted, so the
   step's copy onto those paths, which clears them first, waits until the orphan's pod ended,
   asking every 10 seconds.
   At the run's end the executor deletes the orphans no step took up, then the run's volume and
   staged files; housekeeping deletes the journal of runs that no longer run.

9. **Timeouts.** An orphan keeps the deadline it was made with (`activeDeadlineSeconds`); adopting
   it extends nothing, and a step's time limit counts from when its pod started. A suspended run
   that no worker takes up within `QED_ADOPT_SECS` is abandoned (decision 2). Each stop counts an
   interruption of the job, so a run that itself stops its worker still ends `failed` after
   `MAX_INTERRUPTIONS` and its attempts (stubbi/qed#310).

10. **A worker that may have lost its lease touches nothing.** The executor makes no Job, copy or
    deletion for a run once the run's lease may have run out: `QED_LEASE_SECS` less a margin of
    a quarter of it, at most 10 seconds, after the send time of its last successful renewal, or
    of the claim before the first, on the worker's own clock; at once when the renewal was
    refused or the worker puts its jobs back. The next worker takes a run up only after its lease
    ran out on the database's clock, so a worker that lost contact with the database stops before
    the next one lists the run's Jobs. Its run's end then leaves the volume and Jobs to whoever
    has the run. It writes nothing of the run's live record (`run_steps`, `run_log_chunks`) either
    (`verify::DbObserver`): taking the run up clears that record, and the next worker writes it
    again from its own steps. Each write is one transaction that holds the run's row (`for key
    share`) and asks the fence again right before its commit (`runs::Holds`). Taking the run up
    locks that row for update before it clears the record, so it waits for a write still open
    and clears what that write commits; a write whose statements run after the run was taken up
    finds its fence ended and rolls back. What is left rests on the fence's own premise, that the
    worker's clock keeps the database's pace over one lease. A fence can also lapse while the
    claim still holds, when a renewal comes late but the job was not claimed again meanwhile. The
    writes skipped then are not made again, so recording the run makes its live record agree with
    the steps it records (`runs::settle_steps`). The verdict and attestation do not depend on the
    live record.

    A claim is told from a later claim of the same job by its mark (`jobs.locked_at`, set by
    each claim). A renewal, the lock a record takes, a completion (of a sweep and a publish job
    too), a publish job's deferral, a failure, a wait for room and an abandon of the run hold only
    under the claim's own mark, so a worker whose lease ran out,
    and was claimed again, even by itself, writes nothing of the job or its run. A run is taken up
    or made `running` only in a transaction that first locks the job under its claim, requires
    its lease to run on the database's clock and renews it (`jobs::hold_lease`,
    `runs::take_up`, `runs::create_claimed_run`); otherwise nothing is made and the claim counts
    as one whose lease was lost. A run made `running` is therefore one the lease expiry finds,
    and suspends or abandons, if that lease runs out later; one made after it ran out would be
    kept from the reaper and counted as running for good.

    On one worker each run's fence is one task's own: the task registers it before it makes the
    run's directory (`KubeExecutor::fence`) and holds the registration (`kube::Registered`) until
    it removed the directory. While it holds it, no other task of the worker registers the run, so
    none takes it up or makes its directory, and what the executor holds of the run (its volume's
    state, what was taken up) was made under that registration. A step uses, and a run's end
    deletes, only what was made under the registration of the run's fence; dropping the
    registration forgets it, and what the cluster holds of the run stays for the next worker and
    the reaper. A task whose claim ran out and that stalled, at any point, therefore neither joins
    a later claim's run nor removes anything of it.

11. **Library replay roots** are taken up the same way. A root put back by a stop keeps its run id
    and objects until `QED_ADOPT_SECS` later (`library_replays.adopt_until`), and so does a root
    whose lease ran out less than `QED_ADOPT_SECS` ago; its next claim runs under that run id,
    with `library_replays.resumes` counted. Jobs that cannot be listed put the root back to run
    under a new id.

12. **What is not adopted.** Pair groups' batch pods (ADR 0046), strict dependency readback Jobs,
    counted replay retries (their deadline is set when they are submitted) and steps with network:
    they run again. Runs of the local executor. A release that moves the verifier pin changes every
    step's identity, so its runs are taken up, their Jobs are orphans no step takes, and each step
    runs again, as today.

13. **The record says so.** An adopted attempt's `kubernetes_timing` names where its result came
    from (`adopted.from`: `journal` or `job`), the Job's name and the identity. A journaled
    attempt keeps the earlier worker's timing. The step's `started_at` and `finished_at` are when
    the adopting worker asked for the step and got its result. `qed_runs_taken_up_total` and
    `qed_step_attempts_adopted_total` count what happened.

## What the trust model keeps

- The trusted side reads the same three things (`docs/verification.md`, "The trust boundary").
  Exit codes still come from the API server: read by the adopting worker from the pod, or from
  the pod status the earlier worker read and journaled, which the adopting worker reads itself.
  An identity is computed from the Job as the API server stores it, so an annotation alone never
  makes a Job one to follow.
- The journal is a new place the trusted side reads exit codes and output digests from. Only the
  worker writes it, as it writes the run's live record and its verdict; under
  `0401_access_roles.sql` it is an ordinary table, which the site may read. No pod reaches the
  database. The log and the archive it names live in the staging bucket, which `collect` pods
  reach with pre-signed URLs for other keys only, and both are checked against the journal before
  they are used.
- Equal identities mean the same Job spec and the same input bytes as the attempt this worker's
  own pipeline asks for. The outputs are either the exact bytes the earlier worker checked, or
  copied back from the volume after the step was the last to write them. The log is the one the
  earlier worker read from the start, or one that no verdict reads (decision 6). A result
  therefore counts only when its inputs and outputs are exactly those a fresh run would check.
- A run's steps may now have run under two workers. Its attestation lists each step's record,
  log and exit code as before, and says which attempts were adopted.
- A step that escaped gVisor could already change the volume for every later step of its run
  (ADR 0024). Adoption adds no reach: an orphan's outputs are copied back and read like those of a
  Job the worker made itself.

## Consequences

- A restart by a crash, and a release that keeps the verifier pin, cost a run the time the next
  worker takes to start, not the run. From 4 to 19 Dec 2026 that would have kept the runs of 67
  of the 131 releases and of every crash restart. A release that moves the verifier pin restarts
  its runs, as today.
- One journal row and one log object per step attempt; both go with the run. Step Jobs stay until
  their attempt is journaled, a few seconds longer than before, and a finished one that no worker
  reads stays 40 minutes instead of 10.
- The stopping worker no longer deletes its runs' Jobs and volumes, so the next worker starts with
  the quota as full as it was. The suspended runs' jobs are claimed first and take that room back.
- No RBAC change: the worker already lists, gets and deletes Jobs and reads pods and their logs in
  `qed-verify`.
- Each step attempt with an identity hashes its inputs once more (the copy onto the volume hashes
  them too) and writes one journal row and one log object; a run taken up reads the journal twice
  per attempt.
- Tests: `kube/tests/library_root.rs` ports aqora-io/pisa's `scripts/k8s_scale.py`: on a fake
  cluster whose Jobs outlive their worker, it kills the worker of a library replay root while its
  first step runs, while its kernels run, and at both one after the other, and checks that the next
  worker ends with the record of a run nobody stopped, step for step, and that no step Job was made
  twice. `kube/tests/adopt.rs` checks that changed inputs, another image or command, a changed log
  or archive in the bucket, and a followed Job that failed are not adopted, that orphans in the way
  are deleted, and that a worker past its lease makes no Job and deletes nothing. It also checks
  that a Job whose spec or annotation was changed is not followed, that a copy waits for an orphan
  that reads the same paths, that a lease that runs out while a run is taken up fails the
  take-up, that a journaled attempt is read with the adopting worker's own reading, that a task
  stalled between fencing its run and its first step, past its lease, keeps a later claim on the
  same worker from the run until it let go and then changes nothing of it, that what a
  registration made goes with it, that a Job left without room holds its paths until it is gone,
  and, against
  Postgres, the verify path end to end: a worker stops mid-run (`app::release_held`), and the next
  one records the run once under its id with a fresh run's verdict and step Jobs. The database
  tests check suspension, claims that take such jobs first (before interactive checks, within the
  budget, a resumed check while batch work holds its part, a resumed batch run never in a run held
  for checks), taking up, abandoning, expiry, an expiry that uses an attempt, the claim's mark, that a
  claim whose lease ran out takes up no run, makes none, completes nothing and waits for no room,
  and the journal. `kube/cluster.rs` checks against a mock API server that only a pod a Job owns
  by UID counts, for its node and its end too, that a Job of the same name with another UID is not
  followed, and that a removal deletes only the Job of its UID.
