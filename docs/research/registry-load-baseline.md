# Production registry load baseline

9 December 2026, UTC. Internal measurement for #234. This report contains aggregate
measurements only. Source identities, owner receipts and individual private attestations
stay in the restricted measurement directory.

## Workload and deployment

The reviewed `scripts/bench/registry-load` plan fixes three successive waves of eight
private jobs, using one, two and four independent client identities. Each wave contains
six distinct valid Lean 4.36.0-core cases, one repeat of the arithmetic source and one
ordinary compiler rejection. The six cases cover arithmetic, propositional logic,
binary trees, lists, records and recursive functions. Local pinned native Lean accepted
all 18 distinct valid cases. The duplicate is a verification rerun control, never counted
as a fresh proof. The plan has no Mathlib dependency.

The production deployment and verifier profile remained fixed at QED commit
`7db2429c926198db43f45cdaba73473cf2ab6df1`. Exact service image digest suffixes:
web `e91ef4e25a2b7fb3337420b7db7197b37fcdf8665337bbaba2ec5b9307a9bbf4`,
worker `57fa57c24f4a3b31266eb07d25f56f7938f2d8dd786f54e774e48ba670e9a2f4`,
verify `66ab43fd8bcc2982b63b863d3ac60b93391e806491f0a217e9b9b9323d158b95`. The service performed
sandboxed build and export, six counted kernel replays, analysis and attestation sealing.
The workload did not estimate arbitrary large projects or prove autoscaling capacity.
No extra runner nodes or worker replicas were requested.

## Results

All 24 jobs reached their expected terminal verdict in the first attempt: 21 passed
(18 fresh proofs and three reruns), and three were rejected by the ordinary build path.
No job faulted, retried or was refused. All 24 exact owner-scoped seals were checked.

| Concurrent client identities | Fresh jobs | Job p50 (s) | Job p95 descriptive (s) | Queue p50 (s) | Accepted to finish p50 (s) | Fresh proofs/s | Peak job overlap |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 6 | 117.038 | 142.416 | 282.722 | 405.038 | 0.008171 | 1 |
| 2 | 6 | 117.806 | 142.115 | 302.334 | 424.437 | 0.008169 | 1 |
| 4 | 6 | 117.818 | 122.193 | 273.652 | 395.814 | 0.008662 | 1 |

`measure.py` calculates fresh throughput as six divided by elapsed wall time from the
first fresh acceptance to the last fresh finish. Job and queue durations come from
individual server timestamps. The accepted-to-finish median is computed over individual
sums; it is not the sum of the two medians. With six fresh jobs per wave, the descriptive
nearest-rank p95 is the maximum, not a population percentile.

Across 18 fresh passes, p50 execution was 117.818 s, p50 queue 285.420 s and p50
accepted-to-finish 412.710 s. Rerun job durations were 123.206, 122.366 and 113.131 s.
Ordinary rejection job durations were 41.583, 41.208 and 39.425 s.

## Dominant costs

The first arithmetic proof illustrates the process overhead. Its build step used 41.694 s
(24.227 s stage in, 8.196 s stage out, 9.261 s job); the container itself ran about 2 s.
Export used 30.439 s (10.172 s stage in, 8.191 s stage out, 12.075 s job); its container
also ran about 2 s. Kernel execution was about 40.75 s on the critical path, including
memory-admission waits around 30.6 s. Trusted preparation, analysis and sealing together
took about 0.23 s. These are measurements of one proof, not additive p50 statistics.

The near-identical service times and observed overlap of one explain why adding clients
never materially increased throughput. The class scheduler reserved a single slot for
this class while other configured small-class slots remained idle. The capacity-sharing
change should be evaluated against this fixed baseline with a separately authorized
fresh cohort. The other latency opportunities are trusted staging and scheduling delay.
Keep the independent replay profile and per-step isolation fixed when measuring them.

## Signed inclusion and cleanup

The final gate passed at 03:39:46 UTC. The runner used the pinned Ed25519 key, verified
the contiguous suffix from signed head 1012 to head 1038, matched all 24 exact attestation
digests with redacted public log entries and rechecked the unchanged service image pins.
A separate read-only verifier independently reproduced the result. No benchmark proof
was published. The eight temporary credentials (four originally issued, four replacements)
were all revoked; exact primary-database readback found eight revoked, zero active and all
four dedicated verification grants disabled. The temporary token files were then removed.

Signed inclusion is separate from execution. The median first validated signed observation
after job completion was 1,684 s, 2,048 s and 2,778 s across the three waves. These are
observation delays under the ordinary hourly checkpoint cadence, including the wave-level
polling schedule, not exact signing time. None of those delays is included in the job or
queue medians. Faster publication and faster verification need distinct budgets.
