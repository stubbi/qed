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
of signer operations and produced 25 anchors. These numbers are from the
bounded-chain release before the attempt ledger. The later rate-limited
benchmark uses the actual reservation gate and ages only its disposable
fixture reservations between backlog passes to simulate the ordinary hourly
cadence. It does not make 25 production submissions in six seconds. A second
local run with that gate passed all 27 anchors: the four 100,000-entry
passes took 1.626, 1.778, 1.663 and 1.665 seconds; the no-op scan took
1.635 seconds, and the incremental head took 1.579 seconds. The two runs
are not a controlled overhead comparison. The signer re-read the entire
100,000-entry chain on each pass. Bounded working memory does not remove
that linear validation work. Production database and public transparency
service throughput are not measured here. Do not extrapolate this sample
into a capacity or signed-latency guarantee.

## Release stages

Deploy the reviewed bounded-chain and durable-gate code with the current
one-hour cadence, faster mode off, existing dedicated signer identity and
pinned public Rekor v1 endpoint. Only the database and worker-side signer files change; the common
verifier log-validation implementation remains unchanged. Before the switch,
check the active signer is unique, the prior signer has stopped, the latest
signed head and anchor are verifiable, and the current unsigned gap is below
4,096 with at most one pending anchor. A larger initial backlog requires
separate review of the external anchor volume. Do not run an older sign-head
binary alongside it. A pass can exceed Kubernetes' termination grace when
many remote calls are slow. A stopped pass retains committed heads and
anchors. The next signer validates the chain again and checks any duplicate
Rekor response before recording it.

A separate opt-in configuration rollout must qualify a shorter interval. A target of
300 seconds would reduce the scheduling component of terminal-to-signed
latency; actual latency also depends on validation, backlog and process
availability. The current bound of eight anchors per pass at 300 seconds
could make up to 96 logical submissions per hour under steady backlog.
Do not shorten the interval by itself. The staged rate-limited implementation
commits every logical attempt to an append-only database ledger, caps all
new-binary attempts at twelve per rolling hour and attempts at most one
anchor per fast pass. Every signed head remains queued until checked
anchoring. The optional 300-second schedule measures time from pass start,
without queuing missed ticks. Keep the ordinary cadence after deployment
until the unique new signer has continuously covered at least one hour of
attempts and the user explicitly approves the external rate. This initial
hold matters because older signer attempts are absent from the ledger.
The cap measures attempt reservations on the trusted synchronized database
clock, not exact external receipt times. Retries and cancelled attempts count;
a duplicate may additionally fetch the same remote entry. The old binary
must never run concurrently or resume external submission after activation.
Reverting the fast setting retains the new ledger and its cap.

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

The fast mode has at most twelve logical attempts per rolling hour and at
most one attempt per pass. With no failures and fully filled 4,096-entry
checkpoints this is a theoretical ceiling of 49,152 entries per hour (13.65
per second) of newly checked anchor coverage, not a measured production rate.
Smaller checkpoints, retries and backlog lower that rate. If sustained input
exceeds it, keep the signed and pending states visible and qualify a new
external capacity or inclusion design before changing the budget.

The signer role can check the current conservative reservation count without
reading individual head coordinates:

```sql
select count(*) from log_rekor_attempts
where attempted_at >= clock_timestamp() - interval '1 hour';
```

After fast activation, compare the existing oldest-unsigned and
oldest-unanchored timestamp gauges with the operator's observation time.
For the bounded ordinary workload, target signed observation within about
300 seconds plus measured validation and polling. Require checked anchor
observation within two fast intervals without growing pending backlog. A
rate refusal or failed provider check pauses qualification; it is not a
reason to retry immediately or increase the budget. If lag persists, return
to the ordinary cadence using the capped binary. Record incomplete samples
rather than claiming a five-minute guarantee during maintenance or outage.
