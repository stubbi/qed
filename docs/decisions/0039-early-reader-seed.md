# 0039: Predict reader configuration bytes in the initial archive

Status: proposed, 8 Dec 2026. Amended by ADR 0047: the trial follows the shared replay
selector, which names one exact pair or every pair of one library image.

## Context

Two clean exact-pair runs after the reader-batch and fast-poll changes finished
in 162.020 and 160.391 seconds. The shared reader collector remained on the
critical path. Its Job operation took about 25 to 27 seconds, including 23 to 25
seconds from Pod start to container start, while its reported container duration
was zero seconds. Its raw archive was 1,037 bytes. The small input transfer still
requires a full collector startup.

The standard Statement pair's comparison configuration is determined by the
target and target module. The advisory export kernel's configuration is also
determined if it reads the original unrestricted export. If the worker later
restricts the export, it chooses a different input path. These predictions are
not a substitute for the trusted pipeline's ordinary input preparation.

## Decision

Leave `QED_EARLY_READER_SEED_CANARY` unset. The operator may set it to `on` only
with the exact Kubernetes shared-replay canary, advisory reader batch (ADR 0037)
and qualified comparator derivation (ADR 0035). That comparator qualification
must match the exact current verifier pin. Only the selected Statement pair
with advisory export readers and a compatible configuration shape can use it.
The prediction is bounded to eight export-reader configs and 16 KiB of config
bytes. A different profile or oversized prediction leaves ordinary staging.
The candidate cannot opt in.

The worker predicts the existing comparator JSON and export-reader JSON bytes
for the original solution export path, using the exact run path and standard
axiom list in their existing representations. The run fixes this optional
policy before its first Job. The worker attempts the prediction only as part
of the existing initial pair preparation (ADR 0024). It claims the unused
`scratch` and `comparator` roots and common `exports` parent, in addition to the
initial batch's existing claims. It requires an empty logical scratch, an
absent logical comparator directory, a real exports directory and no conflicting
tracked volume entries for the predicted roots. It adds explicit directory and
file records only. No inference about the exports descendants or extra removal
is made from the prediction.

The worker constructs a private temporary archive input directory under its
existing staging directory. It links only explicitly scanned ordinary regular
files from the initial batch into the overlay, after checking their paths and
ancestors, and writes predictions as new regular files there. The existing
archive writer reads the combined entries and checks the original file hashes
and sizes against the scan and the predicted file hashes against their bytes.
The worker verifies the linked original paths still name the same files and
removes the overlay before upload. No speculative file enters the logical run
paths. If the optional overlay cannot be created or linked, the initial batch
uses the ordinary source and entries before any collector is attempted. A
packing, identity or collector failure retains the existing fault behavior.

Only a successful checked collector updates the tracked volume map. The
trusted pipeline still performs every analysis, restriction and comparison
preparation in its usual order, computing all actual export digests and
configuration bytes. The later reader batch and each ordinary mount scan
compare those actual bytes with the tracked map. A different restricted
export or config is copied as before. A predicted file that is absent from an
actual mounted root is removed before that reader runs. A skipped reader
gains no mount. The seeded bytes have no role in deciding or recording a
proof result apart from the ordinary inputs independently prepared and checked.

Matching actual files and directory metadata require no second reader
collector. No new mount, permission, resource limit, credential, proof
condition or verifier image input is introduced. The existing fast terminal
poll policy and memory retry semantics are independent of the seed.

## Qualification

Use the same sealed pair, worker and verifier images, library, resource limits
and other canary settings with and without early seeding. Check the prepared
JSON bytes against the actual pipeline, verified archive entries and hashes,
ordinary mismatch and stale-file removal, collector counts, required kernel
results and full latency. Test cold and warm repeats and concurrent runs.
Do not infer a latency saving from the smaller number of collectors alone.
Remove this setting to restore the existing initial batch. A new verifier pin
needs the existing comparator qualification before the seed can be used again.
