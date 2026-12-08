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
- The unsigned new digest is then mounted from the registry in an offline qualification step.
  Compare SHA-256 digests of canonical tar streams of both complete workspaces, including
  the file names, bytes, links, modes, owners and modification times. Check the old and new
  compiler trees the same way (their extraction timestamps may differ). Check both exact
  `library.json` files, the Lean Git hash, the complete merged name set and that every merged
  file shares its original package file's inode. Run `lake --no-cache --no-build build` with
  the new image mounted read-only. In a separate writable scratch project, copy the pinned
  toolchain, manifest and dependency declarations and link all nine read-only packages into
  `.lake/packages`. Build only the new `QedLinkedSmoke` library, which imports
  `Mathlib.Algebra.Ring.Basic`, then repeat `lake --no-cache --no-build build QedLinkedSmoke`.
  Verify the project's compiled module exists, its manifest and links stay unchanged, and the
  original workspace still has the measured SHA-256. Record both images' compressed layer sizes.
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
build failures and post-build changes. The real registry repack and gVisor qualification have
not run yet.
