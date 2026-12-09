# Internal research: recent public single-file Lean runner baseline

Observed 2026-12-09, at approximately 03:08 UTC. Read-only public GitHub Actions metadata. No proof submitted, workflow retriggered, credential created, or other live change made for this research. For internal planning only; do not publish competitor comparisons on QED's site/API/MCP.

## Actual timing

The twelve latest completed successful runs returned by the public repository's `check-proof` workflow listing at selection time (PR check titles and creation times shown below). For all twelve, the Actions jobs endpoint returned a single `check` job on `ubuntu-latest`, with completed successful single-file guard and actual `Compile and audit axioms` step (not an early skip); the job concludes success. The workflow source's final `Fail unless accepted` gate distinguishes an accepted verdict from a merely completed shell invocation. The scope of this single-file workflow includes proofs, reductions and statements and may include shorter revisions of existing proofs. The exact changed file was separately checked for one representative run; not established for the other eleven, so call this a single-file Lean-check sample rather than twelve verified proof-file additions.

Durations are seconds, from public ISO timestamps to one-second resolution. Queue is workflow created_at to job started_at; job is job started_at to completed_at; total is created_at to completed_at (not the less precise workflow updated_at). Checkout/restore/audit are each the indicated Actions step's duration. Steps are sequential except workflow-level overhead, so the measured restore time is a real cost on the critical path.

| Run (job details source) | PR | Created UTC | Queue | Job | Checkout | Restore | Compile & axioms | Lean/cache fallback step | Total |
|---|---:|---|---:|---:|---:|---:|---:|---:|---:|
| [48218274061](https://github.com/lefttosolve2/open-math-agents/actions/runs/48218274061) | 231643 | 03:06:05 | 3 | 113 | 8 | 79 | 16 | 0 | 116 |
| [48218260002](https://github.com/lefttosolve2/open-math-agents/actions/runs/48218260002) | 231650 | 03:05:58 | 3 | 75 | 4 | 40 | 24 | 0 | 78 |
| [48218255774](https://github.com/lefttosolve2/open-math-agents/actions/runs/48218255774) | 231641 | 03:05:56 | 3 | 100 | 5 | 73 | 16 | 0 | 103 |
| [48218256030](https://github.com/lefttosolve2/open-math-agents/actions/runs/48218256030) | 231584 | 03:05:56 | 4 | 87 | 5 | 43 | 32 | 0 | 91 |
| [48218241749](https://github.com/lefttosolve2/open-math-agents/actions/runs/48218241749) | 231644 | 03:05:51 | 3 | 70 | 8 | 40 | 17 | 0 | 73 |
| [48218225884](https://github.com/lefttosolve2/open-math-agents/actions/runs/48218225884) | 231646 | 03:05:44 | 3 | 122 | 20 | 77 | 18 | 1 | 125 |
| [48218212654](https://github.com/lefttosolve2/open-math-agents/actions/runs/48218212654) | 231647 | 03:05:38 | 3 | 87 | 12 | 46 | 19 | 0 | 90 |
| [48218103458](https://github.com/lefttosolve2/open-math-agents/actions/runs/48218103458) | 225465 | 03:04:49 | 4 | 86 | 6 | 51 | 19 | 0 | 90 |
| [48218038711](https://github.com/lefttosolve2/open-math-agents/actions/runs/48218038711) | 231630 | 03:04:20 | 3 | 202 | 43 | 88 | 61 | 0 | 205 |
| [48218029444](https://github.com/lefttosolve2/open-math-agents/actions/runs/48218029444) | 224618 | 03:04:16 | 3 | 141 | 48 | 52 | 30 | 0 | 144 |
| [48217972078](https://github.com/lefttosolve2/open-math-agents/actions/runs/48217972078) | 231638 | 03:03:51 | 3 | 117 | 4 | 71 | 16 | 1 | 120 |
| [48217966799](https://github.com/lefttosolve2/open-math-agents/actions/runs/48217966799) | 231637 | 03:03:48 | 3 | 125 | 5 | 84 | 13 | 0 | 128 |

| Metric | min | p50 | mean | sample max (nearest-rank p95) |
|---|---:|---:|---:|---:|
| Queue | 3 | 3 | 3.17 | 4 |
| Job | 70 | 106.5 | 110.42 | 202 |
| Checkout | 4 | 7 | 14 | 48 |
| Restore | 40 | 61.5 | 62 | 88 |
| Compile & axioms | 13 | 18.5 | 23.42 | 61 |
| Lean/cache fallback | 0 | 0 | 0.17 | 1 |
| Total | 73 | 109.5 | 113.58 | 205 |

The restore step accounts for 744 of 1,325 summed job seconds, 56.15%. This is the clearest observed cost for an alternative with already-authorized immutable compiled artifacts on a nearby or mounted store. The workflow's fallback toolchain/Mathlib cache step was 0 or 1 seconds in these jobs, consistent with warm cache hits, not a measured cold source build. The shortest/longest measured jobs were 70 and 202 seconds. No inference that every workload is this fast or that GitHub has a 3-second overall queue SLA follows from twelve success-conditioned jobs. The sample excludes failures and jobs that never finish, and neither estimates throughput capacity under sustained load nor addresses unpublished/other checker modes. The earlier 750-second anecdote is not representative of these current successful runs.

## Exact representative workload and observed toolchain

Run [48218274061](https://github.com/lefttosolve2/open-math-agents/actions/runs/48218274061) has public [head commit c5b018afd2a6c6baf681fa5e05026e7411676a27](https://github.com/lefttosolve2/open-math-agents/commit/c5b018afd2a6c6baf681fa5e05026e7411676a27), adding exactly [proofs/mo-288037.lean](https://github.com/lefttosolve2/open-math-agents/blob/c5b018afd2a6c6baf681fa5e05026e7411676a27/proofs/mo-288037.lean), 273 added lines, no deletions. The [workflow at that head](https://github.com/lefttosolve2/open-math-agents/blob/c5b018afd2a6c6baf681fa5e05026e7411676a27/.github/workflows/check-proof.yml) checks one file, lints, pins Formal Conjectures from [data/catalog.json](https://github.com/lefttosolve2/open-math-agents/blob/c5b018afd2a6c6baf681fa5e05026e7411676a27/data/catalog.json)'s upstreamCommit then restores `/mnt/oma/elan` plus `/mnt/oma/fc/.lake`, with a cache key derived from the pinned commit. The catalog meta is google-deepmind/formal-conjectures@9097e2f90e66d2f6244209cb1c07f7120d17ec53. Its [lean-toolchain](https://github.com/google-deepmind/formal-conjectures/blob/9097e2f90e66d2f6244209cb1c07f7120d17ec53/lean-toolchain) is `leanprover/lean4:v4.33.1` and its [lake-manifest.json](https://github.com/google-deepmind/formal-conjectures/blob/9097e2f90e66d2f6244209cb1c07f7120d17ec53/lake-manifest.json) pins mathlib at `0df444a360eaa60ab8c11dca51a86af692955474`. This pin matches the environment named in QED ADR 0024; the eleven other heads' catalog contents were not fetched to establish their exact pins individually.

For this proof specifically: 116s submission-workflow-created→job-end, 113s job, 79s restore, 16s compile and audit, 8s checkout, 3s queue. The proof is a suitable exact public workload for an authorized comparative future benchmark, not a QED result. Keep the exact commit, proof bytes, Lean/pinned dependencies and claim-identification stable; report compile+axioms and full QED verdict separately (the latter also performs independent kernel replays, sealed evidence, and dependency controls). No QED matched run for these proof bytes was established in the checked repository fixtures/docs or earlier recorded trial summaries.

## Existing QED evidence (not workload-matched)

- `docs/decisions/0035-derive-advisory-comparator-export.md` lines 7–13: actual warm exact-pair production run 187.85s, both counting module kernels about 12s each, comparator stage-in 41.44s / 83,252,837 bytes.
- `docs/decisions/0037-batch-pair-reader-inputs.md` lines 6–18: actual clean local comparator derivation run 196.767s; clean reader-batch trial 179.238s. The latter shared collector took 28.126s and aggregate archive was 1,075 raw bytes.
- `docs/decisions/0039-early-reader-seed.md` lines 6–13: actual clean early-reader-seed trials 162.020 and 160.391s, with remaining shared collector 25–27 seconds dominated by pod start to container start rather than bytes.
- Recent authorized production registry scale test, [aggregate measurement](registry-load-baseline.md): 24 jobs across waves of 1/2/4 clients, 18 fresh passes, 3 duplicate reruns, 3 intended rejections. Fresh p50 job 117.818s, queue p50 285.42s, observed overlap 1 in all waves, measured throughput 0.00817/0.00817/0.00866 jobs/s. These are ordinary core-Lean workloads with QED's independent replay profile, not the above Formal Conjectures proof inputs. The linked aggregate report records final signed inclusion and credential cleanup.
- ADR 0024 contains modeled times; do not treat its scenario arithmetic as actual end-to-end measurements.

A separate historical exact-source comparison already exists in [QED PR #197](https://github.com/stubbi/qed/pull/197). Two live shared-replay pair canaries with fresh solutions, a reused checked challenge and both counted kernels passing ran in 172.884 s and 174.861 s, against that exact source's GitHub job at 121 s (1.43x and 1.45x runner time). The earlier per-module QED run took 250.582 s. The pair checks and QED evidence are stricter than a single Lean compile and axiom audit. This is an actual matched source comparison for the earlier pair, not a result for the current 12-job public cohort or a measurement after the elastic scheduler change.

Current data therefore does **not** establish that QED beats this runner on latency for an identical proof, or achieves 10x on single-proof end-to-end verification. It identifies separate actionable costs: external runner cache restore, QED's audited job placement/reader overhead, and queue/concurrency saturation. Native registry artifact qualification should be evaluated separately from the full independent QED verdict, reporting cold/warm dependency availability versus total receipt-to-sealed-result time.

## Reproducibility

Public listing: `gh run list -R lefttosolve2/open-math-agents --workflow check-proof --status success --limit 12 --json databaseId,createdAt,startedAt,updatedAt,headSha,displayTitle,url,event,status,conclusion`. At a later time this lists newer runs; use the fixed run IDs above for the frozen cohort.

For each run use `gh api repos/lefttosolve2/open-math-agents/actions/runs/<run-id>/jobs` (e.g. [run 48218274061 job JSON](https://api.github.com/repos/lefttosolve2/open-math-agents/actions/runs/48218274061/jobs)); read each job and step's started_at/completed_at/conclusion. Source file metadata: [commit JSON](https://api.github.com/repos/lefttosolve2/open-math-agents/commits/c5b018afd2a6c6baf681fa5e05026e7411676a27). The precise p50 here is the ordinary median, averaging middle two observations. For n=12, nearest-rank p95 is the maximum and is descriptive only, not a reliable population percentile.
