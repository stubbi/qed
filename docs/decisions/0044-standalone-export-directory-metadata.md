# 0044 Prepare empty standalone export directories during input copy

Status: proposed, 9 Dec 2026.

## Context

In 18 successful fresh standalone core verification runs, the median input copy for
the export step took 10.20 seconds. Every one of those raw input archives was 79 bytes,
the encoded size of a single description directory entry. The export stage mounts the completed read-only
project and an empty description directory. The previous stage has copied the
project back, so this extra collector is needed for directory metadata even if
the project has no additional input bytes to copy.

A local fixture exercises the worker's actual archive and collector code with the
standalone build and export mount sets. The two steps used four collectors before
this change, in addition to two step Jobs. No Lean or Kubernetes latency is measured
by this fixture.

## Decision

The standalone source pipeline may prepare the export description directory when
it prepares the build command. The worker includes exactly two directory entries
in the build's otherwise necessary input archive if:

- The trusted command is the ordinary, offline standalone build with the original
  read-only source and writable `.lake` mounts.
- The export root contains only the empty, real description directory.
- No corresponding path is recorded on the run's volume.
- The ordinary copy is needed and both new entries fit its existing entry limit.

The worker holds a disjoint write claim on the export root while preparing it.
This claim is not a Pod mount. No source data from another run, file contents,
or new write or read mount is introduced. The input archive, digest, signed plan,
collector, copy-back and step Job are otherwise unchanged. A failed collector keeps
its ordinary failure or deferral behavior. Missing or unexpected directories and
existing volume state leave the ordinary copies in place. The export step still
compares its current mounts with the tracked volume state before dispatch.

The preparation does not apply to repository projects, pairs or strict registry
steps. Local execution still creates the export directory through the ordinary
export path and ignores the transfer hint.

## Qualification

The same fixture checks raw and gzip archives, unchanged build/export mount sets,
unchanged output bytes, and separate fresh run volumes. Selected runs use three
collectors for the two steps rather than four, and the later export step records no
input collector. The build archive differs from the ordinary archive only by the
two directory entries. An occupied export tree, a previously tracked directory, or
a build with no input changes cannot select an extra copy. A refused collector
continues to defer the run through the existing typed refusal.

Measure actual gVisor export stage-in latency and full run latency after deployment
on the same pinned environment and capacity, with unchanged counted checks and
exports. The production latency improvement remains unmeasured until that readback.
