# 0034: Compress staging archives on the wire

Status: proposed, 7 Dec 2026. Amended by ADR 0047: the trial follows the shared replay
selector, which names one exact pair or every pair of one library image.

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
- Record the codec and raw and wire archive sizes for completed staging in that
  attempt's sealed Kubernetes timing evidence. Sum completed input copies if an
  attempt performs both shared pair preparation and its own copy. Only the attempt
  performing the preparation records its bytes. An absent sample means no copy
  completed. These are packed payload sizes, excluding plans, indexes and retries,
  not network byte counters.

## Exact-pair qualification

Keep `QED_STAGE_CODEC=raw` (the default). The proposed `QED_STAGE_CODEC_CANARY=gzip1` is accepted
only with the Kubernetes executor and `QED_SHARED_MODULE_REPLAY=canary:...` (ADR 0026). It reuses
that policy's exact environment ID, library image digest and pair input fingerprint. This is a
separate opt-in from the counted replay memory tier. No candidate can set it. Other pairs and
projects retain raw staging, even on the same worker.

The trusted pipeline supplies the choice for the whole run. The executor fixes it when it records
the run's volume and checks it again for each step and retry, including two initial steps racing
to create the volume. A mismatch faults before copying. The batch preparation and both collectors
use the fixed codec. No additional credentials, mounts, permissions, output limits or verifier
trust rules change. Setting a global gzip codec and this canary together is refused.

A raw baseline and the gzip trial must use the same pinned images and sealed pair. Measure the
actual collection path under the production limits, including worker compression/decompression,
copy Job times, object transport and verdict evidence. A smaller archive on a host does not
measure staging latency or collector resource use. Qualify the staging and replay memory trials
individually before comparing them together. Leave the canary unset until the reviewed production
qualification; remove it to return the exact pair to raw without changing other runs.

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
4. Enable only in a reviewed exact-pair qualification after the matching verifier is live. If it reduces end-to-end verification latency without increasing
   faults or exceeding resource limits, consider enabling in the production worker
   through the reviewed cloud configuration. Revert to `raw` to stop using gzip.

The local tests compare ordinary archives in raw and gzip mode and check their exact
lengths and digests. They do not establish production throughput, resource costs,
or a speedup on the GitHub comparison. No production qualification has run.

A hosted measurement over a mock transport, #198 at `4c9a1d14`
([run 48007242293](https://github.com/stubbi/qed/actions/runs/48007242293), 8 Dec 2026), ran the
collect library under runsc with a 512 MiB limit at 0.25 and 2 CPU. The archive of compiled
modules and exported files was 114.8 MB raw (114,763,747 bytes) and 26.8 MB as gzip
(26,817,079 bytes). All five round trips out and in kept the exact extracted tree, and all ten
transfers stayed under 512 MiB with no OOM kill. At 0.25 CPU, gzip took 6.30 s out and 7.80 s in,
against 4.80 s and 5.51 s raw. The mock is a file-backed HTTP adapter. It measures no HTTPS, S3
or contention, so it says nothing about end-to-end staging time in production.

## Coordinated release

The staging codec, pair preparation and advisory comparator memory hint (ADR 0024)
share the release with the gated shared replay implementation (ADR 0026). Pair preparation uses
the same archive writer and verified receiver as other input copies. The fresh
output-directory checks and individual step mounts still apply. The preparation's
completed archive sizes do not disappear when a step needs no subsequent copy.
The comparator retains the full limit when counted. Raw staging and process-per-module
replay remain the production defaults. Hosted profile run [47989372369](https://github.com/stubbi/qed/actions/runs/47989372369)
and the failed broad-import hosted run [47984892749](https://github.com/stubbi/qed/actions/runs/47984892749)
are prior measurements, not qualifications of this integrated tree. Require its
own CI, review and the production gates before enabling either optional mode.
