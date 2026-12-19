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
   classes, so that the room the suspended run holds goes back to it. A job that resumes a run
   never leads or joins a pair group. The reaper and the room count a suspended run as running.
   With `QED_ADOPT_SECS=0` nothing changes from today.

2. **The worker that claims the job takes the run up.** Right after the claim, one transaction
   (`runs::take_up`) clears `jobs.resume_run` and makes the run `running` again under the same id
   when it is the job's, suspended less than `QED_ADOPT_SECS` (1800 s by default) ago, and under
   the environment the job chooses now. It counts the resume (`runs.resumes`) and clears the run's
   live record (`run_steps`, `run_log_chunks`). A run it does not take up (the window passed,
   another environment, inputs that changed, a job that ended before its run) is abandoned, and
   the job gets a new run, as today. So is a run whose Jobs cannot be listed (decision 3).
   Housekeeping abandons a suspended run whose window passed or whose job no longer names it; the
   reaper then deletes its objects. The pipeline runs from its first step, in a work directory
   that starts empty.

3. **Finding the run's Jobs.** Before the pipeline starts, the executor lists the Jobs labelled
   `qed.so/run=<run id>` in `qed-verify` with their pods. It deletes, and waits until they are
   gone, every `collect` Job and every step Job without an identity (decision 4) or whose pod has
   no node: a copy and a pod that never started are cheap to make again, and a half-done copy must
   not run beside a new one. The other step Jobs, running or ended, are the run's orphans. A
   running orphan holds its share of the run's memory (`qed.so/reservation`) and counts as a live
   pod of the run, so the run's new Jobs go to its node, where the volume is attached. An orphan
   the run's memory has no room for, or on another node than the others, is deleted. A step that
   waits for memory an orphan holds asks every 10 seconds whether the orphan ended.

4. **A Job says what it ran on.** Each step Job carries annotations written by the worker that
   made it: `qed.so/identity`, `qed.so/inputs-sha256`, `qed.so/seq`, `qed.so/paths` (what its step
   mounts and writes) and `qed.so/reservation`.

   - The inputs digest is the SHA-256 of the canonical JSON (RFC 8785) of every item under each
     path the step mounts, as the run directory holds it while the step holds its paths, which is
     what the worker copies onto the volume: for each relative path, a directory, a file with its
     size, its executable bit and the SHA-256 of its bytes, or a link with its target
     (`transfer::Item`).
   - The identity is the SHA-256 of the canonical JSON of `qed.step-job/v1`: the Job's spec as
     `spec::step_job` makes it for the attempt under a fixed name, with the step's own directory
     (`.qed/steps/<n>`) numbered 0 and before placement, and the inputs digest. The spec names the
     run in its labels and volume, the verifier image and the environment image by digest, the
     command, its environment, its working directory, every mount and whether it is read-only, the
     memory and CPU it requests and may use, the runtime class and the pod's deadline.

   The adopting worker computes the identity of each attempt its own pipeline asks for, from its
   own run directory, and takes an earlier result for that attempt only when the identities are
   equal. A step whose command, image, limits, memory or input bytes differ in any way gets no
   earlier result. Step pods and `collect` pods have no service account token, and the worker's
   Role is the only one that makes Jobs in `qed-verify`, so no pod can write these annotations.

5. **An ended attempt is journaled before its Job goes.** When a step attempt's Job has ended
   without a sandbox error, its outputs, if it writes any, are copied back and checked, and its log
   is at most 16 MiB, the worker records the attempt in `run_step_journal`: the run, the identity,
   how the container ended as the API server reported it (exit code, signal, time limit, memory
   kill), the attempt's timing, the SHA-256 and length of its log, and the name, paths and checked
   index of its copy back. The log's bytes go to the staging bucket at
   `tmp/runs/<run>/journal/<identity>.log`; the archive is already there. Then the worker deletes the step's
   Job, and the run goes on past the step only once the deletion succeeded. A worker that meets the
   same identity takes the attempt from the journal: it reads the log and the archive from the
   bucket and checks each against what the journal names before it changes anything, then unpacks
   the archive into its run directory, as the copy back did, and sends the log to the step. No Job
   runs. When either does not check out, the attempt runs again. An attempt that is not journaled
   runs again.

6. **A result that ended while no worker ran** is read from its Job. Step Jobs stay until their
   attempt is journaled, and an ended step Job lives `QED_ADOPT_SECS` plus 10 minutes
   (`ttlSecondsAfterFinished`, 600 s before). For an orphan whose identity matches, the worker
   follows its pod as it follows a Job of its own, and the exit code comes from the pod's status.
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
   makes its Job, the worker deletes, and waits until they are gone, the orphans that mount or
   write a path the step mounts or writes. A step's inputs come from the steps before it, so an
   orphan in its way could only be adopted by a step whose inputs that step is about to change.
   At the run's end the executor deletes the orphans no step took up, then the run's volume and
   staged files; housekeeping deletes the journal of runs that no longer run.

9. **Timeouts.** An orphan keeps the deadline it was made with (`activeDeadlineSeconds`); adopting
   it extends nothing, and a step's time limit counts from when its pod started. A suspended run
   that no worker takes up within `QED_ADOPT_SECS` is abandoned (decision 2). Each stop counts an
   interruption of the job, so a run that itself stops its worker still ends `failed` after
   `MAX_INTERRUPTIONS` and its attempts (stubbi/qed#310).

10. **A worker that may have lost its lease touches nothing.** The executor makes no Job, copy or
    deletion for a run once the run's lease may have run out: three quarters of
    `QED_LEASE_SECS` after the send time of its last successful renewal, on the worker's own
    clock, or at once when the renewal was refused or the worker puts its jobs back. The next
    worker takes a run up only after its lease ran out on the database's clock, so a worker that
    lost contact with the database stops before the next one lists the run's Jobs. Its run's end
    then leaves the volume and Jobs to whoever has the run.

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
  Exit codes still come from the API server: read by the adopting worker from the pod, or read by
  the earlier worker and journaled.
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
  are deleted, and that a worker past its lease makes no Job and deletes nothing. The database
  tests check suspension, claims that take such jobs first, taking up, abandoning, expiry and the
  journal.
