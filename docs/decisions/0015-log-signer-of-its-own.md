# 0015 The log signing key lives in a process of its own

Status: proposed, 6 Dec 2026.

## Context

The worker signed the log head every hour and anchored it in Rekor. The same process runs
verifications: it unpacks archives that step pods wrote, parses exports and describe lines, and
reads logs, all of them produced by code QED did not write. The trusted side bounds and checks
that input ([verification.md](../verification.md), "The trust boundary"), but a bug in that
code would run in a process that also holds the signing key. Whoever holds the key can sign any
message as QED, including a head over a chain that never existed.

The key was also the reason the worker ran as exactly one replica: two workers could each sign
and anchor heads.

## Decision

1. `qed-worker sign` is a long-running command that signs and anchors the head every
   `QED_HEAD_INTERVAL_SECS`. It opens a database pool, loads the key and the Rekor client, and
   serves `/healthz`. It builds no executor, loads no Lean environment and takes no job. It
   refuses to start without a key.
2. The signer trusts no stored head. Before it signs, it re-checks the whole chain and that the
   last signed head is an entry of it and carries its own key's signature. It anchors only heads
   that are entries of the chain and carry that signature. When a check fails it signs and
   anchors nothing, and the age of the oldest unsigned entry and of the oldest unanchored head
   both grow, which the worker exports as metrics.
3. In production it runs as its own Deployment, `qed-signer`, in `stubbi/cloud`. It is the only
   pod that mounts `qed-log-signing`. Its network policy allows the database and Rekor only.
   The worker's Deployment mounts no key and loses its egress to Rekor.
4. `qed-worker serve` and `drain` still sign when a key is configured. Local runs and tests keep
   one process. Production gives the worker no key.

The same image runs both commands, so the pins, signatures and SBOM of the worker image cover
the signer.

## Consequences

- A fault in the code that reads step outputs cannot read the key or sign an arbitrary message,
  and a head it stores is refused unless this signer signed it.
- The signer keeps no state of its own; it reads the database. While the worker and the signer
  share one database role, a compromised worker can delete heads and rewrite `log_entries`, and
  the signer would then sign a chain that does not extend what it signed before. Heads already
  anchored in Rekor would contradict that chain in public, so the rewrite is visible, not
  prevented. Separate roles, with the worker unable to change `log_heads`, `log_head_anchors`,
  `signing_keys` or existing `log_entries` (stubbi/qed#132), close this, and come next.
- The worker still writes verifications and appends them to the log, as its job requires. A
  compromised worker can append a fabricated record, and the signer seals it with the rest.
  Witnesses who reproduce runs remain the check on a record's content.
- Only one process signs. A second worker replica would not sign or anchor anything. Scaling the
  worker out still needs its concurrency limits per cost class to hold across processes; today
  they hold per process.
- One more Deployment with one replica; `stubbi/cloud` sets its memory limit from a
  measurement. A signer that is down or refusing delays signing and anchoring.
  `QedLogHeadNotSigned` alerts on the first; an alert on
  `qed_log_oldest_unanchored_timestamp_seconds` covers the second.
- `QED_HEAD_INTERVAL_SECS`, the key's file and its 1Password item are unchanged.
