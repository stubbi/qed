# 0060. Seal FC statement pairs before advisory replay

Accepted on 21 December 2026 at the owner's request. This amends the timing
of advisory work in ADR 0021. The proof obligations are unchanged.

Two public statement pairs exceeded an external 1,790 second deadline during
the last advisory kernel. There was no final record. The required path must
finish independently of diagnostic success.

For a single statement pair using the exact reviewed FC module profile, keep
the source builds, module check, export analysis, target and axiom checks,
both counted module kernels and seal. If a reader or comparator starts
counting, or the profile changes shape, use the whole existing pipeline.
The environment profile identifies the available policy. The step list and
tool hashes identify what actually ran. The sealed run limits name the
separate diagnostic timeout. The claim never lists a pending kernel as a pass.

The CLI writes the declarations and atomically replaces the requested output
before diagnostics. A witness signs that same required result. A pass starts
a separate unsigned report linked by the sealed attestation digest. Consumers
must match the digest, including after interrupted runs with a reused path.
No missing, rejected, timed-out or incomplete advisory changes a verdict.

The worker enables this path only by operator setting, after every worker
understands the new reservations. Group, resumed, dependency trial and
capture paths retain their existing policy. A passing job hands its single
place to diagnostics in the verdict transaction. The new place counts as
batch work and expires without renewal. Only the two sealed exports are
shared read-only with a new run directory. The old observer, lease and slot
claim are never used. The reaper sees both active kinds of work.

Each advisory command has at most 60 seconds. Production stops dispatching
after eight minutes including preparation and scheduling. The reservation
expires after ten minutes even on a worker crash. The ordinary reaper can remove any
leftover Jobs and volumes for two minutes before a cancelled reservation
releases its capacity. The report is best effort. A worker interruption loses
only diagnostics. Retrying them must never resubmit a verdict.
