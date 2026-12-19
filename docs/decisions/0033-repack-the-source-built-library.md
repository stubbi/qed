# 0033: Repack the source-built library without rebuilding its modules

Status: proposed, 7 Dec 2026. A narrow amendment to ADR 0008, ADR 0019 and ADR 0032.

## Context

The first signed Formal Conjectures library was built from source in
[Library images run 47743341280](https://github.com/stubbi/qed/actions/runs/47743341280),
at `3806fb83ecaf3dcba09f975f56f3d8b927de472e`. Its offline build took 16,632 seconds.
The image is `ghcr.io/stubbi/qed-env@sha256:55057dd838ca4ad97a4743b55655f3c0084e1267a05ed02a78465b0f01e723e6`.
Its signed verifier base is
`ghcr.io/stubbi/qed-verify@sha256:536049c8aabe75c653f6b608d156c3b640715a26862dbf0987e3adff01cfbb11`.
ADR 0032 changes only the import directory layout. Its source pins, fetch logic and toolchain
are unchanged. Every module the verifier takes as given still has to come from QED's offline
source build.

## Decision

- Retain the source build as the default. Allow an explicit layout-only repack of the one
  immutable, source-built library above in the existing main-only `Library images` workflow.
  A caller supplies the signed current verifier digest as before. The old library and verifier
  digests are fixed in reviewed code, not caller inputs. The recipe must still match ADR 0032's
  merge commit `c65359161baff91b5082e75e1731e4a58e78e5c3`.
- Verify the old library's signature and SBOM attestation against the exact workflow identity
  and source-build commit. Verify the old and new verifier images with the existing Images
  workflow identity. No library source is fetched or recompiled by the repack.
- Copy the library and apply `merge-libraries.sh`, the same root-disjointness check and hard-link
  merge used in the source build. Keep the full workspace at its old absolute path. Change
  only the `lean_path` in `library.json` from the nine recorded directories to `lib/lean`.
- The unsigned new digest is then mounted from the registry in two offline qualification steps.
  The first runs as root with read-only image mounts, with no Lake or package execution. It
  compares SHA-256 digests of canonical tar streams of both complete workspaces, including
  the file names, bytes, links, modes, owners and modification times. Check the old and new
  compiler trees the same way (their extraction timestamps may differ). Check both exact
  `library.json` files, the Lean Git hash, the complete merged name set and that every merged
  file shares its original package file's inode. Full compiler identity includes files that uid
  65534 cannot read, such as `bin/leanmake`. The second step runs as uid and gid 65534, with
  the same immutable read-only image mounts. Measure the workspace SHA-256 before running
  `lake --no-cache --no-build build`. In a separate writable scratch project, copy the pinned
  toolchain, manifest and dependency declarations and link all nine read-only packages into
  `.lake/packages`. Build only the new `QedLinkedSmoke` library, which imports
  `Mathlib.Algebra.Ring.Basic`, then repeat `lake --no-cache --no-build build QedLinkedSmoke`.
  Verify the project's compiled module exists, its manifest and links stay unchanged, and the
  original workspace still has the measured SHA-256. Record both images' compressed layer sizes.
- The one unsigned candidate pushed by [run 47984748391](https://github.com/stubbi/qed/actions/runs/47984748391)
  at `fcec8c6f47d25c462e084820823b75a17adbb546` may be qualified again without repacking. The
  run established workspace equality but stopped when the unprivileged tar could not read
  `bin/leanmake`. A main-only dispatch with both `repack_existing` and `resume_failed_repack`
  enabled requires its original signed verifier,
  `ghcr.io/stubbi/qed-verify@sha256:db04094b6aacbec03908f59eac2751a13c54ffd972f3a0e8adaff8d296f64fae`.
  The unsigned candidate is fixed in reviewed code at
  `ghcr.io/stubbi/qed-env@sha256:ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef`.
  Require the original recipe, linux/amd64, source, revision, version, verifier base and repack
  source labels. Verify the source signatures as before. Repeat both qualification steps without
  using the earlier result or accepting a caller-supplied candidate digest. The revision label
  still identifies the original repack; the signature and SBOM attestation identify the tested
  main workflow that finally qualified it.
- A failed check leaves the candidate unsigned. A passing candidate uses the normal library
  image signature and SBOM attestation, and its OCI label names the source image digest.
  This is not a verification of any submitted result. The attestation for each actual
  verification still records what ran; all existing independent kernel checks remain required.

## Consequences

The old library was compiled from source once. The repack makes no changes to those bytes,
so it need not compile the same sources a second time to change their directory layout. No
other library qualifies for this path, nor does a changed recipe. The new digest requires the
usual reviewed cloud pin and production gVisor qualification, including a project linked to
the read-only packages and a repeat no-build check in the production runtime. The earlier
offline linked-project check runs before signing. Production gVisor qualification remains a
separate gate. Review the size and the qualification logs first. The local fixture tests cover
changed files, names, timestamps, manifest and toolchain, missing hard links, linked-project
build failures, post-build changes, unreadable compiler files in the smoke step and resumed
candidate identity. The real registry repack completed, but the first offline qualification
failed before signing. The resumed candidate `ab24a654` was then signed in
[Library images run 47990341868](https://github.com/stubbi/qed/actions/runs/47990341868), which
signs only after the offline linked-project check passes.

Hosted gVisor qualification of `ab24a654` passed in #194 at `7db04329`
([run 47997908506](https://github.com/stubbi/qed/actions/runs/47997908506), 8 Dec 2026). It ran
the linked-project check with the signed image and the deployed verifier under runsc, with 2 CPU,
10 GiB, no swap, no network, uid 65534 and the library read-only. All four Lake phases passed:
`workspace-no-build`, `linked-dependencies`, `linked-build` and `linked-repeat-no-build`. The
library workspace hash and the compiled linked module's hash were unchanged through the repeat
no-build check. The trial took 59.4 s, with a cgroup peak of 1.78 GB (1,778,503,680 bytes). This
covers the library extracted and bound read-only on a hosted runner. Mounting the image as a
Kubernetes image volume, and the general registry delivery path, need their own qualification.
Production gVisor qualification in the cluster remains outstanding.
