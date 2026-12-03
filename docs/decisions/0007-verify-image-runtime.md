# 0007: The verify image runs on Debian as uid 65534 and is released when its inputs change

Status: proposed, 3 Dec 2026.

## Context

AGENTS.md asks for images that run as non-root on a minimal base. `qed-web` and `qed-worker` run on
distroless `cc-debian13` as uid 65532 without a shell, and `scripts/tests/test_pipeline.py` and
`scripts/smoke-image.sh` hold every published image to that.

The verify image is what every step pod runs (docs/verification.md, "Kubernetes"). Its steps need
more than a binary:

- `fetch:source` and `fetch:dependencies` are `/bin/sh` scripts that run `git`
  (`crates/qed-verify/src/pipeline.rs`, `run_project`), and Lake runs `git` to clone packages. git
  needs its helpers, libcurl and CA certificates.
- The Kubernetes executor sends a step's standard output to a file through
  `/bin/sh -c 'exec "$@" > /qed-step/stdout'` (`crates/qed-worker/src/kube/spec.rs`).
- A step runs the submission's own code, which can start any program the image has through Lean's
  `IO.Process`. A shell gives it nothing more.

Step pods run as uid 65534 (`runAsUser` in `kube/spec.rs`), the user that local runs drop to with
`setpriv`. Debian names it `nobody`.

Every attestation records the image its steps ran in. If each merge published a new verify image,
even one that changes only the site, every release would look like a new verifier.

## Decision

1. The final stage of `deploy/verify/Dockerfile` is Debian bookworm-slim, pinned by digest, with
   `git` and CA certificates at pinned versions from a snapshot.debian.org time. It keeps Debian's
   `/bin/sh` and runs as `65534:65534`. Its Rust stage is rust 1.100.1 on bookworm: the compiler CI
   tests with, and no newer glibc than the runtime has.
2. `scripts/smoke-image.sh` checks the image the way step pods use it: it runs as 65534:65534 on a
   read-only root with no capabilities and no network; `qed-verify --version` names the commit and
   tag; `/bin/sh`, `git`, and `lean` and `lake` of both toolchains start; the exporters and the
   kernels the environments name are there.
3. The Images workflow publishes the verify image only when one of its own inputs changed since the
   last successful release: `VERIFY_PATHS` in `.github/workflows/images.yaml` (the workspace
   manifests and lock file, `crates/qed-core`, `crates/qed-verify`, `migrations`, `deploy/verify`,
   `deploy/lean`, `.dockerignore` and `scripts/build-image.sh`). `scripts/release-images.sh`
   decides. With no successful release recorded, records it cannot read, or a recorded commit that
   is not an ancestor, it publishes the image. A run started by hand follows the same rule. The
   hand-off sends exactly the images the release published.
4. Nothing else departs from AGENTS.md. The image holds no secret, its build context is what
   `.dockerignore` lets in, and it is signed and attested like the others.

`test_pipeline.py` lists this departure (`RUNTIMES`) with this record; another image cannot take it
without a record of its own. It also fails when `qed-verify` or `qed-core` gains a dependency on
another crate of the workspace that `VERIFY_PATHS` does not name.

## Visibility, for the owner to decide

Recommended: make `ghcr.io/stubbi/qed-verify` public.

- Step pods then pull it without a credential. Namespace `qed-verify` admits no Secret (its quota
  allows none, and the Jobs carry no pull secret). A private image needs registry credentials on
  every QED Lean node, which are the nodes that run submitted code.
- Anyone can pull the image an attestation names and run the same steps (docs/verification.md,
  "Trust model", item 2). Witnesses can run exactly what QED ran.
- Its contents are public software (Lean, lean4export, lean4lean, Debian packages) and `qed-verify`,
  built from this Apache-2.0 repository. Made public, it shows the verifier's binary before the
  repository itself is public.

Kept private, the cluster needs node-level pull credentials for ghcr.io on the QED Lean pool (a
change in stubbi/cloud), and witnesses build the image themselves.

## Consequences

- The image is about 7 GB unpacked: the two Lean toolchains (2.9 GB and 3.1 GB, measured on the
  same release tarballs unpacked), lean4lean and the two `qed-export` builds (about 0.24 GB each).
  A QED Lean node pulls it once after it boots. CI and the Images workflow delete preinstalled
  software from the runner first (`scripts/free-runner-disk.sh`).
- An attestation's verify image changes only when the verifier's inputs change.
- While a release's hand-off fails (the owner steps in docs/deployment.md are not done), the last
  successful release stays old, and each release publishes the verify image again.
- `qed-worker` still carries a `qed-verify` of its own for local runs and the measuring shim. Runs
  through the Kubernetes executor record the verify image, never the worker's copy.
