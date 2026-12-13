# 0047: The fast path for every pair of one library image

Status: proposed, 13 Dec 2026. Amends ADR 0026 (its rollout gates gain stages between the exact
pair and `all`) and ADRs 0034 to 0039 (each setting follows the shared replay selector's scope,
which can now be one library image).

## Context

QED is checking the 66,260 pairs of the Left to Solve import in `v4.33.1-fc-9097e2f9`. In the
13 Dec production pilot a pair took about 430 s of container wall time and about 960 s of step
elapsed time.

The exact canary pair went from 850.359 s cold to 130.218, 139.984 and 148.770 s isolated
(issue #175, 8 Dec), with the settings of ADRs 0026 and 0034 to 0039 that stubbi/cloud enabled
for it. Two of the three samples used the early reader seed. Each of those settings follows
`QED_SHARED_MODULE_REPLAY=canary:...`, which names one pair's input fingerprint, so no other pair
gets any of them. Shared replay alone has a wider form, `all`, and ADR 0026 holds it back until
its hosted, production and bounded-memory gates pass.

Counted kernels without shared replay import the library once per run module, 25 to 30 s each
under gVisor (ADR 0026). With shared replay the canary's two counted kernels took about 12 s each
(ADR 0035). A Left to Solve pair has 2.36 challenge modules on average, plus its solution.

Two of the settings did nothing from 8 Dec to 13 Dec. `QED_COMPARATOR_DERIVE_CANARY` in
stubbi/cloud named the verifier of `84663aa`, and production pinned later verifiers from
stubbi/cloud#376 (8 Dec) on. `Config::allows_comparator_derive_canary` requires the two to match,
and the early reader seed (ADR 0039) requires the derivation. The worker neither logged nor
counted the mismatch. stubbi/cloud#429 removed both settings on 13 Dec, and its CI now fails a
verifier hand-off while the derivation names another verifier. On 13 Dec production pins
`qed-verify:main-20261213073119-1d98933@sha256:9da51b1cf29bf11c35f303c55e4405a8125dc94400e31a83db3aaf43e214be73`
(stubbi/cloud#431).

## Decision

1. **A selector for one library image.** The value
   `QED_SHARED_MODULE_REPLAY=env:<environment-id>:<library-image-sha256>` selects every pair run
   in that environment whose admitted library image has that digest. A run in another
   environment, in the same environment with another image digest, or in a core environment keeps
   the ordinary path, and so does every project and source run. The worker matches the run's
   loaded environment ID and its bound `environment` image, as it does for `canary:`. No request
   can select it. `canary:` still selects exact pairs (decision 7), and `off` stays the default.
2. **One scope for every dependent setting.** `QED_REPLAY_MEMORY_CANARY`, `QED_STAGE_CODEC_CANARY`,
   `QED_COMPARATOR_DERIVE_CANARY`, `QED_WARM_PLACEMENT_CANARY`, `QED_PAIR_READERS_PRESTAGE_CANARY`,
   `QED_FAST_TERMINAL_POLL_CANARY` and `QED_EARLY_READER_SEED_CANARY` accept either scoped
   selector and apply to the runs it selects. Each keeps its values and its own conditions: the
   Kubernetes executor; a Statement pair and an advisory comparator for the derivation and the
   reader batch; the reader batch and a current comparator pin for the seed. Each still refuses
   `off` and `all` as the selector, and a value of `all`. ADRs 0034 to 0039 define each trial on the
   selector's runs, and a cohort must measure the combination that will run, so the settings share
   the selector's scope. The operator turns one off by removing it.
3. **The 5 GiB tier keeps its retry.** The scope changes which runs enter the tier and nothing
   else. A counted shared kernel command first runs at 5 GiB. Any unsuccessful outcome runs the
   same command once more in full at 10 GiB, and only that result decides the check. A full shared
   attempt that runs out of memory falls back to one process per module at 10 GiB. Insufficient time
   for the retry is a fault (ADR 0026).
4. **A setting that applies to no run is reported.** At start the worker compares
   `QED_COMPARATOR_DERIVE_CANARY` with `QED_VERIFY_IMAGE`, and the selector's environment and
   library with `QED_ENVIRONMENT_IMAGES`. For each setting such a mismatch keeps from every run, it
   logs a warning and sets `qed_fast_path_inactive{setting,reason}` to 1. The reasons are
   `verifier_mismatch`, `library_not_admitted`, and for the settings that depend on another,
   `comparator_derive_inactive` and `replay_selector_inactive`.
5. **The derivation stays bound to one verifier.** It does not follow the deployed verifier pin.
   ADR 0035 requires a requalification for each new verifier image, and ADR 0039 makes the seed
   depend on it. The derivation runs `comparator-derive` from the verifier image, which writes the
   comparator's input, and the attestation records its identity as `solution_export_sha256`.
   Following the pin would extend a qualification to code that nobody measured. A stale pin costs
   speed and changes no check: the run stages the renamed export as before, which took 41.44 s for
   83 MB in ADR 0035's trial. Refusing to start on a mismatch would stop the worker at every
   verifier pin the image hand-off opens, so the worker reports it and goes on.
6. **Rollout.** Setting `env:` in stubbi/cloud is a reviewed configuration change. It comes after
   the worker that understands it is pinned and after the cohort below passes. An older worker
   refuses the value and does not start. `all` stays refused wherever it was.
7. **A cohort is a list of exact pairs.** `canary:<environment-id>:<library-image-sha256>:` takes
   up to 128 pair fingerprints, comma-separated, with optional spaces after a comma. With one
   fingerprint it is ADR 0026's exact pair. The cohort runs under such a list and not under
   `env:`, because only the list keeps the fast path to the cohort while its results are read.
   Under `env:` the worker would put the import's next pairs on the fast path as soon as it had
   claimed the cohort's. Changing the configuration then does not stop that in time: the worker is
   one replica, replaced on every change with 60 s of grace (stubbi/cloud
   `deploy/apps/qed/worker.yaml`), so its running runs are abandoned and their jobs queued again. With `QED_CLASSES` at `M=0` the cohort's own abandoned pairs would
   wait with the rest. The list is fixed before the cohort starts and holds across restarts.
8. **The cohort runs ahead of the backlog.** A batch item is queued at priority 120. On 13 Dec
   about 9,900 pairs of the import were queued in class M, weeks of work at the pilot's 12 pairs an
   hour. `qed-worker prioritize-batch <batch-id> --priority <n>` gives the queued jobs of one
   verification batch another priority; lower runs first, and jobs that started keep theirs. It
   changes when a run starts, never what a run checks or a verdict. A client still cannot choose
   a priority (ADR 0017). The owner runs it in the worker pod, like `issue-verification-token`.

## Gates

Each ADR set a gate for using its setting beyond the exact pair. The measurements recorded in
these ADRs meet none of them for every pair of the environment. The cohort below is this
environment's qualification. It does not qualify `all`, another environment or another image.

| Setting | ADR | Gate the ADR sets | What the ADR measured | Met for `env:` |
| --- | --- | --- | --- | --- |
| `QED_SHARED_MODULE_REPLAY` | 0026 | Hosted qualification of both counted kernels on overlapping and independent workloads with cgroup peaks; matched production runs per module and shared; a bounded-memory run whose full fallback passes | runsc fixtures importing `Lean.Meta`, 6 modules: 34.3 to 8.0 s and 31.7 to 5.7 s; the exact production pair. Formal Conjectures and large disjoint closures were not measured | No: the bounded-memory qualification is not recorded (#195) |
| `QED_REPLAY_MEMORY_CANARY=5Gi` | 0026 | The exact pair after a matched full-limit baseline. "Do not generalize the tier from this canary" | Hosted run 48000618986: ten runs at 5 and 10 GiB accepted, peak about 0.79 GB. The exact pair at 5 GiB: both counted kernels about 12 s (ADR 0035) | No. ADR 0021 measured 5.3 GiB for one process on `mo-327780` natively, so some pairs may need the 10 GiB retry |
| `QED_STAGE_CODEC_CANARY=gzip1` | 0034 | Both codecs under production limits, near the packed limit too; stage times, collector CPU and peak memory from trusted observations; concurrent runs; enable only if end-to-end latency falls without more faults | Nothing recorded: "No production qualification has run" | No |
| `QED_COMPARATOR_DERIVE_CANARY` | 0035 | The same pair with and without, under gVisor limits, warm, cold and concurrent; a requalification for each new verifier | One clean run of 196.767 s (ADR 0037) against 187.85 s before (ADR 0035); 83 MB fewer transferred | No, and the current verifier is not qualified |
| `QED_WARM_PLACEMENT_CANARY` | 0036 | A same-release baseline without the hint, cold and warm, under concurrent load. "Even an improvement on this pair cannot qualify a default" | Nothing recorded | No |
| `QED_PAIR_READERS_PRESTAGE_CANARY` | 0037 | The same pair with and without, raw and gzip, warm, cold and concurrent, with advisory memory retries | One run each: 196.767 to 179.238 s | No |
| `QED_FAST_TERMINAL_POLL_CANARY` | 0038 | The same pair unset and set, and API request volume and refusals beside a default run "before any wider use" | 162.020 and 160.391 s with the reader batch (ADR 0039) | No |
| `QED_EARLY_READER_SEED_CANARY` | 0039 | The same pair with and without, cold, warm and concurrent, with a current comparator qualification | 130.218 s without it, 139.984 and 148.770 s with it (#175, draft ADR 0040 in #203) | No: both samples with the seed were slower |

## The cohort

The cohort is the 71 Left to Solve pairs of the 13 Dec pilot (#267). The pilot ran them one
process per module, partly under the verifier of `cdfdd99` and partly under that of `1d98933`:
the pin moved during the pilot (stubbi/cloud#431). So the pilot is no matched baseline. The cohort
runs each pair twice on the same pinned worker, verifier and library: batch A one process per
module, then batch B on the fast path. A's verdicts are compared with the pilot's; a difference
other than a crash that #267 now records as a fault is reported.

### Steps

1. The image hand-off pins a release with this change, worker and verifier from one main commit.
   No other image pin merges until step 8 ends. If one does, start again at step 3.
2. Write the cohort down in the qualification record: for each pair its batch item key, its pilot
   run and its pair fingerprint (`qed-verify pair-fingerprint` on the candidate's spec). Leave out
   a pair whose fingerprint is the current exact canary's, since it takes the fast path in A too,
   and say so.
3. Batch A. The client submits the cohort's items as one new batch. The owner runs
   `qed-worker prioritize-batch <A> --priority 110` in the worker pod. The selector still names
   the one exact canary pair, so A runs one process per module.
4. Wait until every job of A has ended (`done` or `failed`). A job of A retried after step 5
   would take the fast path.
5. A stubbi/cloud pull request sets
   `QED_SHARED_MODULE_REPLAY=canary:v4.33.1-fc-9097e2f9:<library digest>:<the cohort's fingerprints>`,
   with `QED_REPLAY_MEMORY_CANARY=5Gi`, `QED_STAGE_CODEC_CANARY=gzip1`,
   `QED_WARM_PLACEMENT_CANARY=on`, `QED_PAIR_READERS_PRESTAGE_CANARY=on` and
   `QED_FAST_TERMINAL_POLL_CANARY=on`. The derivation and the seed stay off: both need a
   requalification on the pinned verifier. Classes, quotas and the pool stay as they are.
6. Batch B. Once the worker runs with step 5, the client submits the same items again, and the
   owner prioritizes B at 110.
7. Wait until every job of B has ended. From step 5 on, the import's pairs run one process per
   module: the list names no other pair, whatever the worker claims and however long the reading
   takes, and a restart changes nothing.
8. Read the gates below from the sealed records of A and B.
9. If every gate holds, a stubbi/cloud pull request replaces the list with
   `env:v4.33.1-fc-9097e2f9:<library digest>`, and the import moves onto the fast path. If one
   fails, the pull request returns the selector to the exact canary, and the findings go to an
   issue.

### What is compared

A pair counts when both counted kernel steps (v4.33.1's `leanchecker` and lean4lean) ran, with an
exit code, in A and in B. The other pairs are listed with the reason: a build that rejected the
solution, a fault, or a job that ended waiting for room. A run deferred for room leaves no sealed
output, so its count comes from the queue: the sum of `jobs.room_waits` over A's jobs and over
B's, reported beside the jobs that ended for room. A 5 GiB attempt whose 10 GiB retry finds no
room defers the whole run (`NoRoom`, `crates/qed-worker/src/kube/mod.rs`), so B can have more of
these than A.

For each counted pair and each counted kernel, from the deciding attempt:

- **Exit code**, and the pair's verdict.
- **Replayed modules:** the module names in the step's recorded command. A has one command per
  module, B one for all of them. The production kernels run without `-v`, so their logs print no
  `replaying` lines.
- **lean4lean's declaration count:** its `checked N declarations` line in the sealed step log. A
  prints one per module and B one for the step. Where B fell back to one process per module
  (`shared_module_fallback`), it prints one per module too.
- **Time:** the sum of `container_wall_ms` over the attempts in the step's `kubernetes_timing`,
  the 10 GiB retry and the fallback included.

### Gates

Move to `env:` only if all of these hold.

- **Agreement.** For every counted pair, B's exit codes and verdict equal A's, B's command names
  the same modules as A's, and B's lean4lean count equals the sum of A's per-module counts, as
  `same-verdicts.sh` requires of its fixtures. One difference stops the move until it is
  explained.
- **Coverage.** Every counted kernel step of B records `module_replay_mode` `shared`. Count the
  steps with a `shared_module_fallback`: each one is a second replay, one process per module.
- **The 5 GiB tier.** Count `replay_memory_canary.disposition` over B's counted kernel steps. If
  more than one in five is not `accepted`, remove `QED_REPLAY_MEMORY_CANARY` before `env:`: each
  full retry costs another pod.
- **Faults.** No pair with a verdict in A has a fault in B.
- **Time.** For each counted kernel, the median over counted pairs of B's time divided by A's is
  below 1. Report beside it each kernel's median time in A and in B, and the medians over counted
  pairs of the whole pair's summed `container_wall_ms` and `total_elapsed_ms` in A and in B. The
  pilot's figures in the context, about 430 s and 960 s a pair, came from the 13 Dec brief and do
  not say which statistic they are. They describe the import, and gate nothing.
- **Kubernetes API.** No refusals or throttling of the worker's requests during B that A did not
  have (ADR 0038).

Then requalify the derivation on the pinned verifier in the same way: batch C of the same pairs
under the same list, with `QED_COMPARATOR_DERIVE_CANARY` set to the pinned verifier, compared with
B on the same images. If `env:` is set by then, the selector goes back to the list for C, and the
import takes the ordinary path until C ends. The seed waits for a batch D, only if C passes.

## Consequences

- One value in stubbi/cloud moves every pair of the environment onto the fast path, and the old
  `canary:` value moves them back. The import's pairs get shared replay without `all`.
- Removing the selector alone stops the worker at start while a setting that depends on it is
  set, as it did before. Remove those settings with it.
- The fast path now covers runs nobody measured one by one. The cohort and the sealed evidence of
  every run are the record. Every check still runs, and the verdict path is the one ADR 0026
  qualified with `same-verdicts.sh`.
- Warm placement observes at most 128 pods in `qed-verify` with one list request (ADR 0036). With
  about 15 runs of six steps at once, plus the image holders, the list can be truncated, and the
  hint then does nothing for that run.
- Fast polling adds at most eight Pod reads per Job. A pilot pair ran 13 steps, each with up to
  two collector Jobs.
- The derivation names one verifier, and the image hand-off pins a new verifier after most
  merges to main. While the derivation is set, stubbi/cloud's CI fails each such hand-off
  (stubbi/cloud#429), so every verifier pin then needs a requalified verifier or the derivation's
  removal in the same pull request. That is the cost of decision 5.
- `qed_fast_path_inactive` makes a stale pin that reaches production visible. The alert belongs
  in stubbi/cloud, as `max by (setting, reason) (qed_fast_path_inactive) > 0` for 15 minutes with
  severity `warning`: a stale pin costs speed and changes no check, and CI stops the common case
  first.
- The cohort runs 142 pair runs ahead of the import, about 12 hours at the pilot's rate, and the
  import waits behind them.
- Not verified: everything the cohort measures, the new code under the production worker, and
  `prioritize-batch` against the production database.
