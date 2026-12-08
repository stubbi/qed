# 0034: Compress staging archives on the wire

Status: proposed, 7 Dec 2026.

## Context

The worker and the Kubernetes collect Jobs move archives through the staging bucket.
Recent proof exports were about 70 to 83 MB. Copy time is part of verification time.
Sealed step timings now separate the main Job operation from staging. The exports and
compiled files may compress differently. Smaller objects need not make runs faster:
compression consumes CPU in the worker and in the collect pod, which requests 250m
CPU and has a 512 MiB memory limit.

## Decision

- Keep `qed-archive/v1` and its file limits, paths, SHA-256 checks and semantics.
  Keep existing raw plans and indexes byte-compatible. The worker's trusted setting
  `QED_STAGE_CODEC` defaults to `raw`. There is no submission option for the codec.
- Allow `gzip1` explicitly. Use the already locked flate2 crate's Rust backend.
  A gzip plan and index name the codec and the SHA-256 and size of the wire archive.
  The existing archive size and digest still name the exact raw bytes. For an output,
  both representations are capped at `QED_VERIFY_MAX_OUTPUT_BYTES`. For an input,
  the integrity-checked worker plan names the exact lengths; it does not add a
  project size limit. The receiver refuses a mismatch, including a raw index returned
  for a gzip plan. It downloads exactly the named wire length.
- Encode one gzip member at level 1 while writing the existing archive. Keep one
  scratch archive on each side, and upload or download it in the existing bounded
  chunks. Verify the complete wire digest, then the exact decoded size and digest
  using bounded buffers before changing destination files. Read the archive through
  the decoder on a second pass; do not allocate or write a second raw archive.
  Refuse extra gzip members and unsupported variable-length gzip headers. All
  existing archive parsing and file checks still run. The transport does not change
  which kernel results or proof bytes are trusted.
- Record the codec and raw and wire archive sizes of each completed staging
  operation in that attempt's sealed Kubernetes timing evidence. An absent sample
  means no archive was transferred or staging did not complete. These are packed
  payload sizes, excluding plans, indexes and retries, not network byte counters.

## Qualification and rollout

1. Keep raw as the production default. Land the worker and verifier that both
   understand the new codec, with raw mode checked against old collectors and old
   plans. Pin the new verifier image before considering a change to the setting.
2. Qualify both modes with the same ordinary compiled fixtures and actual production
   gVisor limits. Include small inputs, multi-chunk exports, compressible text,
   compiled files, large inputs and outputs near the packed limit. Check the same
   archive digests, extracted file digests and required kernel verdicts. An encoded
   output that exceeds the wire cap faults; gzip must not become the default while
   it causes faults for workloads that fit the raw cap.
3. Measure stage-in and stage-out times and payload sizes, total verification time,
   collector CPU and peak memory from trusted runtime observations. Run repeated
   cold and warm jobs and multiple concurrent runs. Check the worker's responsiveness
   during encoding and decoding. The production Kubernetes step telemetry does not
   currently include trusted CPU or peak memory samples; do not substitute zero or
   parse a step's log. Compare the same pinned inputs, images and resource limits.
4. Enable only in an explicitly configured qualification worker after the matching
   verifier is live. If it reduces end-to-end verification latency without increasing
   faults or exceeding resource limits, consider enabling in the production worker
   through the reviewed cloud configuration. Revert to `raw` to stop using gzip.

The local tests compare ordinary archives in raw and gzip mode and check their exact
lengths and digests. They do not establish production throughput, resource costs,
or a speedup on the GitHub comparison. No production qualification has run.
