# 0015 The log signing key lives in a process of its own

Status: proposed, 6 Dec 2026.

## Context

The worker signed the log head every hour and anchored it in Rekor. The same process runs
verifications: it unpacks archives that step pods wrote, parses exports and describe lines, and
reads logs, all of them produced by code QED did not write. The trusted side bounds and checks
that input ([verification.md](../verification.md), "The trust boundary"), but a bug in that
code would run in a process that also holds the signing key. Whoever holds the key can sign a
head over any chain.

The key was also the reason the worker ran as exactly one replica: two workers could each sign
and anchor heads.

The log is append-only and hash-chained, and each head is anchored in Rekor, so a forged head
contradicts one already anchored (verification.md, "Trust model"). Keeping the key away from
untrusted input makes forging one harder in the first place.

## Decision

1. `qed-worker sign` is a long-running command that signs and anchors the head every
   `QED_HEAD_INTERVAL_SECS`. It opens a database pool, loads the key and the Rekor client, and
   serves `/healthz`. It builds no executor, loads no environment and takes no job. It refuses
   to start without a key.
2. In production it runs as its own Deployment, `qed-signer`, in `stubbi/cloud`. It is the only
   pod that mounts `qed-log-signing`. Its network policy allows the database and Rekor only.
   The worker's Deployment mounts no key and loses its egress to Rekor.
3. `qed-worker serve` and `drain` still sign when a key is configured. Local runs and tests keep
   one process. Production gives the worker no key.

The same image runs both commands, so the pins, signatures and SBOM of the worker image cover
the signer.

## Consequences

- A fault in the code that reads step outputs can no longer reach the signing key.
- Only one process signs. A second worker replica would not sign or anchor anything. Scaling the
  worker out still needs its concurrency limits per cost class to hold across processes; today
  they hold per process.
- One more Deployment with one replica; its memory limit is set in `stubbi/cloud` from a measurement. A signer that is down delays signing.
  `QedLogHeadNotSigned` alerts on that, as it did for the worker.
- `QED_HEAD_INTERVAL_SECS`, the key's file and its 1Password item are unchanged.
