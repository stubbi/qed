# 0037: Batch the prepared advisory reader inputs

Status: proposed, 8 Dec 2026. Amended by ADR 0047: the trial follows the shared replay
selector, which names one exact pair or every pair of one library image.

## Context

The first clean production trial of local advisory comparator derivation (ADR 0035)
finished in 196.767 seconds. It no longer transferred the 83 MB renamed export.
The advisory export reader's remaining stage-in interval was 32.3 seconds for a
548-byte raw archive (370 bytes on the wire). The comparator's interval was 41
seconds for 527 bytes (349 on the wire), including its wait behind the other
copy. These intervals cannot be added. The time of a collect Job and the wait
for the run's copy lock matter even when the transfer is small.

The first clean reader-batch trial finished in 179.238 seconds. Its shared
collector Job took 28.126 seconds; another ordinary input collector took
14.098 seconds. The attempt's aggregate archive size was 1,075 raw bytes.
The worker records paths explicitly returned from a stage-out archive. Creating
an implicit parent directory for a child is not an explicit archive entry, so
its `on_volume` map can hold identical NDJSON files and described directories
without the common `exports` directory record. An ordinary read of that whole
root sends the missing directory metadata. An ordinary fixture with the same
child-only record reproduced the extra collector; the production archive's
individual entries were not observed.

## Decision

Leave `QED_PAIR_READERS_PRESTAGE_CANARY` unset. The operator may set it to `on`
only with the Kubernetes executor and the exact shared-replay pair selector of
ADR 0026. The trial applies only to a Statement pair with an advisory comparator
and advisory export readers. It is separate from the memory, wire encoding,
comparator derivation and warm-placement trials. The candidate cannot select it.

The trusted pipeline finishes preparing the comparator's configuration and all
selected export-reader inputs before dispatching either. If the comparator does
not run, a reader is skipped or cannot be prepared, or a reader counts, use the
existing path. The preparation barrier does not wait for any sandboxed reader,
acquire an execution place or hold the export parsing turn during dispatch.

The first dispatched reader requests one fixed optional input batch. It copies
the worker-prepared `scratch` and `comparator` roots and checks the common
read-only `exports` root. If every export descendant agrees with the tracked
volume and there are no export removals, it includes the missing `exports`
directory record in that same archive. It sends no export file bytes in the
shared batch. If any export content differs, including a legacy renamed export
when ADR 0035's verifier qualification does not match, it leaves the entire
exports tree to ordinary step staging as before. The second reader can reuse
the batch, even if the first reader is still running. The initial pair batch
has its own independent marker. Both readers still compare and copy their own
mounts as needed. No reader receives the other's mount.

The batch holds read claims for those fixed roots before the normal per-step
claims, and uses the existing copy lock, archive, limits and digest checks. A
missing or unscannable prepared root or unexpected item type leaves ordinary
step-local staging to make its own checks. A failed collector remains a fault;
a typed lack of room still defers the run. A successful batch, or a batch with
unmet preconditions, is recorded once for the run. A failed batch is not marked
complete. Existing advisory full-limit memory retries remain unchanged. The
attempt that performs the transfer records its stage-in bytes and time; later
attempts record their own times and any additional transfer.

No new mount, write path, resource limit, credential, network opening, reader
Job or proof condition is introduced. The default path keeps its existing
preparation and dispatch order. Counted readers and other profiles are unchanged.

## Qualification

Compare the same sealed pair, verifier and library pins, resource limits and
other canary settings with and without this flag. Check the complete reader
commands and mount sets, required kernel results, export and archive digests,
copy Job counts and stage-in intervals. Repeat both orders with raw and gzip
fixtures whose export children are recorded without parent metadata; check
that changed exports stay on the ordinary path. Then measure actual gVisor staging and the complete run on warm and
cold nodes. Include concurrent runs and advisory memory retries. An input batch
is not a new verdict and a smaller count of collectors does not prove a latency
saving. Enable only after independent review and a same-release baseline. Remove
the setting to restore individual input staging.
