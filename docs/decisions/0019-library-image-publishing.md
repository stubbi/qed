# 0019: Publish immutable library images independently

Status: proposed, 6 Dec 2026; amended 7 Dec by ADR 0020, which splits the build across jobs of
one run, and by ADR 0021 (the profile the worker binds a library to). Extends ADR 0008 and the
worker-side library volume contract.
A source build and a live gVisor qualification are still required before admitting a digest.

## Context

The same Lean distribution and pinned packages serve many verification requests.
Recompiling them for every proof wastes CPU, and repacking them with every verifier release
wastes network and disk. The kernel profile is independent of these library artifacts. The
verifier must never accept a package cache merely because a source repository claims it works.

## Decision

- A reviewed recipe under `deploy/environments/<id>` names the exact upstream commit,
  toolchain and every transitive package revision. Fetching the recipe's sources and
  dependency manifest is the only networked build phase. Refuse changed pins; discard
  generated caches/artifacts before the offline source build. Run Lake with `--no-cache`
  and `--network=none` for build; the same build's `--no-build` check must pass.
  ProofWidgets' reviewed npm lockfile is verified against its source commit; only
  integrity-pinned packages are prefetched with lifecycle scripts disabled. Build JS
  from source offline before Mathlib, with a checksum-pinned Node.js binary that
  is not copied into the final image. No prebuilt widget bundle is downloaded.
- The recipe builds in the signed verifier by digest, and `deploy/environment/Dockerfile`
  copies only the library directory into a scratch image (ADR 0020). No toolchain duplication
  or runtime entrypoint.
  Its `library.json` records the exact Lean Git hash and the ordered import paths. The
  worker binds those to the currently admitted core verifier profile, its `fresh` kernels in
  module replay (ADR 0021).
- The `Library images` workflow is manual, on reviewed and tested main only. It
  validates the exact tree through the same release gate as the application images,
  uses a fresh hosted runner, and checks the base verifier's existing Images-workflow
  signature before the build. Build and sign only that reviewed recipe into
  `ghcr.io/stubbi/qed-env`; no source-repository credential or production application
  secret enters the build. Sign the resulting digest and attest its SPDX SBOM as
  `.github/workflows/library-images.yaml@refs/heads/main`.
- Cloud activation is a distinct reviewed change that verifies that identity, exact
  digest and SBOM, mounts the same digest in the worker and each step, admits only
  that digest and warms it on the verifier nodes. Do not allow arbitrary environment
  references from submissions. Verify that the compiled library's import closure
  is available read-only under gVisor and that the worker records both image pins.
- Preserve Lake's file timestamp ordering instead of normalizing the image's source
  and build files to one timestamp. The signed digest is the build's identity.
  Compress immutable library layers separately from the verifier; measure image
  bytes, unpacking time and actual warm-hit behavior.
- Start the first source build on a hosted Linux runner. If the full build exceeds
  the runner's disk, memory or time budget, measure the limit; ADR 0020 splits the
  build across jobs of one run, and a fresh dedicated build runner under a reviewed
  cost and credential policy remains the next step. Never fall back to an unqualified
  cache or a partial environment to claim a benchmark.

## Consequences

The application release gate does not have to rebuild all dependency images when
the verifier changes. The first qualified environment uses Formal Conjectures at
`9097e2f90e66d2f6244209cb1c07f7120d17ec53` with Lean v4.33.1 and the pins in its
reviewed manifest. No library image is admitted by this pull request. Qualification
of the signed artifact in the real runtime is a separate gate.
