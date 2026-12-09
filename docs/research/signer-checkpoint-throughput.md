# Bounded signer throughput

9 December 2026, UTC. Internal measurement. The current release signs a head
at the ordinary one-hour interval. The recent approved elastic verification
canary's historical pair took 2,984.442 seconds from its terminal result to
observed signed inclusion (49.7 minutes). That interval includes the polling
wait. It is not the signer's compute time.

## Local experiment

Run on a disposable UTF-8 PostgreSQL 18 database, with `DATABASE_URL` set to
that database:

```sh
cargo test -p qed-worker signer::tests::benchmark_bounded_signer_100k -- --ignored --nocapture
```

The test owner appends synthetic verification rows and valid log-entry
hashes in bounded batches. The signer connects as the actual restricted
`qed_signer_access` role. `MemoryLog` produces real checked Merkle proofs;
there is no network call to Rekor. The synthetic attestations are fixtures,
not Lean results. The timer covers each signer operation, including the
session lock, transaction snapshot, full-chain validation, signature and
checked fake anchor insertion. Fixture preparation and later assertion
queries are outside the timer. One local Mac run produced:

| Observed chain | Treatment | New heads and anchors | Operation (ms) |
| ---: | --- | ---: | ---: |
| 1,000 | First pass | 1 | 19.839 |
| 100,000 | Backlog pass 1 | 8 | 1,560.540 |
| 100,000 | Backlog pass 2 | 8 | 1,473.255 |
| 100,000 | Backlog pass 3 | 8 | 1,490.475 |
| 100,000 | Backlog pass 4 | 1 | 1,669.550 |
| 100,000 | No new entries | 0 | 1,453.402 |
| 100,010 | Ten new entries | 1 | 1,458.959 |

All 27 signed heads had checked anchors and successive checkpoints were at
most 4,096 entries apart. The fixture appended the 99,000-entry backlog in
2,695.099 ms. The four backlog passes advanced 99,000 entries in 6,193.820 ms
of signer operations and produced 25 anchors. The signer re-read the entire
100,000-entry chain on each pass. Bounded working memory does not remove
that linear validation work. Production database and public transparency
service throughput are not measured here. Do not extrapolate this sample
into a capacity or signed-latency guarantee.

## Release stages

First deploy the bounded-chain implementation with the current one-hour
cadence, existing dedicated signer identity and pinned public Rekor v1
endpoint. Only the database and worker-side signer files change; the common
verifier log-validation implementation remains unchanged. Before the switch,
check the active signer is unique, the prior signer has stopped, the latest
signed head and anchor are verifiable, and the current unsigned gap is below
4,096 with at most one pending anchor. A larger initial backlog requires
separate review of the external anchor volume. Do not run an older sign-head
binary alongside it. A pass can exceed Kubernetes' termination grace when
many remote calls are slow. A stopped pass retains committed heads and
anchors. The next signer validates the chain again and checks any duplicate
Rekor response before recording it.

A separate rate-limited release must qualify a shorter interval. A target of
300 seconds would reduce the scheduling component of terminal-to-signed
latency; actual latency also depends on validation, backlog and process
availability. The current bound of eight anchors per pass at 300 seconds
could make up to 96 logical submissions per hour under steady backlog.
Do not shorten the interval by itself. Require an explicit durable rolling
submission budget across retries and restarts and a single anchor attempt per
fast pass. Every signed head remains queued until checked anchoring. Require
independent operator approval of the concrete external request rate before
turning on the faster cadence.

The public service's [November 2026 hardening announcement](https://blog.sigstore.dev/rekor-public-instance-hardening/)
retains support for `hashedrekord`, and its [June 2026 update](https://blog.sigstore.dev/rekor-evolution/)
keeps v1 as the default public log. The [public Rekor documentation](https://docs.sigstore.dev/logging/overview/)
describes availability, not a guaranteed per-client write quota. The local
benchmark does not establish permission to increase public submissions.

For a separately approved fast trial, keep all verifier pins, worker and
signer roles, keys and resource budgets fixed. Measure terminal-to-signed
observation and terminal-to-checked-anchor observation separately using
existing persisted log timestamps, signed inclusion verification and the
oldest unsigned and unanchored metrics. Report the number of attempts,
failures, rate refusals, signed backlog and pending anchors. Treat a growing
anchor backlog, provider refusal, incomplete signature or missing checked
anchor as a failed qualification. Retain deterministic duplicate handling
and bounded retries; do not increase capacity or skip evidence to reduce lag.
