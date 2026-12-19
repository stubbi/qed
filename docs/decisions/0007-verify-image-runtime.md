# 0007 The verify image runs on Debian and tracks its inputs

Status: proposed, 3 Dec 2026. Public verifier image confirmed 4 Dec 2026.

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
   tests with, and no newer glibc than the runtime has. Since ADR 0046 the final stage also has
   bubblewrap, for the sandbox of each member of a batch pod: the snapshot's package at a pinned
   version, checked against its SHA-256, not setuid. Only the final stage installs it, so the
   stages that build the kernels and `qed-modcheck` do not change with it. The pinned 0.8.0-2+deb12u1
   has CVE-2026-87766 (GHSA-pxhw-h44j-8pfx), fixed upstream in 0.12.0, which Debian leaves open in
   bookworm ("intrusive backport"): when bubblewrap makes what it mounts under the new root, it
   follows a parent link, and a link to `/oldroot/...` reaches the host as the user who started it.
   In a batch pod that is the supervisor, which owns the report. It is not reachable there: every
   path a member's sandbox binds under a hidden or covered directory must be its own canonical
   path, which covers every parent bubblewrap makes for it (`local::nested_hidden`); everything
   else bubblewrap makes is on a fresh tmpfs; the members of a pod run one after another; and the
   path claims keep a concurrent batch from writing a parent of a path another batch binds.
   `tests/batch.rs` holds this with a link to `/oldroot` that one batch leaves for the next. The
   move to bubblewrap 0.12 or later comes before ADR 0046's step 4.
2. `scripts/smoke-image.sh` checks the image the way step pods use it: it runs as 65534:65534 on a
   read-only root with no capabilities and no network; `qed-verify --version` names the commit and
   tag; `/bin/sh`, `git`, and `lean` and `lake` of both toolchains start; the exporters and the
   kernels the environments name are there; bubblewrap is the pinned package and not setuid. The
   SHA-256 of `qed-modcheck` and of the counted module kernels, which key the library replay
   (ADR 0048), must be the ones `deploy/verify/keyed-binaries.sha256` names: a change that moves
   one moves that file in the same pull request.
3. The Images workflow publishes the verify image only when one of its own inputs changed since the
   last successful release: `VERIFY_PATHS` in `.github/workflows/images.yaml` (the workspace
   manifests and lock file, `crates/qed-core` without its database modules `db` and `read`,
   `crates/qed-source`, `crates/qed-verify`, `deploy/verify`, `deploy/lean`, `.dockerignore` and
   `scripts/build-image.sh`; docs/deployment.md, "Verifier inputs"). `scripts/release-images.sh`
   decides. With no successful release recorded, records it cannot read, or a recorded commit that
   is not an ancestor, it publishes the image. A run started by hand follows the same rule. The
   hand-off sends exactly the images the release published.
4. Nothing else departs from AGENTS.md. The image holds no secret, its build context is what
   `.dockerignore` lets in, and it is signed and attested like the others.
5. The verifier image is public. For deployments using authenticated registries, step and
   `collect` pods support a pull Secret. When the worker has `QED_VERIFY_PULL_SECRET` set, it
   validates the Secret name and adds it to each pod's `imagePullSecrets`
   (`crates/qed-worker/src/kube/spec.rs`). The kubelet uses the credential. Step containers
   receive neither the credential nor a service account token.

`test_pipeline.py` lists this departure (`RUNTIMES`) with this record; another image cannot take it
without a record of its own. It also checks that `VERIFY_PATHS` covers the verifier's workspace
crates and fails when one of them gains an untracked workspace dependency.

## Registry visibility and production admission

An earlier revision of this record described a private verifier package. The owner chose public
verifier and environment images in the [go-live decision](https://github.com/stubbi/qed/issues/39).
On 4 Dec 2026 GitHub reported public visibility for the verifier package and GHCR returned the
manifest for the digest pinned in production to an anonymous request. The digest was
`sha256:feee302f84b8b6474bc77949e0315af85131f8c9c8acdc1f12d2abafa22c5101`.

The `stubbi/cloud` runbook still describes `qed-verify-pull` as a registry requirement. The worker
passes that Secret name to step and `collect` pods because the current admission policy requires
it. The worker's pod uses `ghcr-pull` for its image pulls, including the verifier image volume
that supplies `/opt` (ADR 0008). Updating those settings and qualifying image pulls on a fresh
node belong to the GitOps rollout. The production boundary uses an image pinned by digest, the
`gvisor-qed` RuntimeClass and the step pod's admission and network policies.

## Reproducing a verdict

Use the digest in the attestation to retrieve the published verifier image. The attestation
also records the inputs needed for an independent reproduction:

1. **The attestation's recorded inputs.** `/v/<id>/attestation.json` and the log's public mirror
   hold the subject's file hashes, or its repository and commit; the toolchain and `lean_githash`;
   the SHA-256 of every tool that ran (`environment.tools`: `lean`, `qed-export`, each kernel, and
   `lake` for the comparator); each step's command line, image digest and verdict; and the SHA-256
   of each export and of the reference table.
2. **The published digests.** The toolchains come from Lean's release tarballs, which the
   Dockerfile checks by SHA-256. In the core environments every tool except QED's own builds is a
   file of those tarballs: `lean`, `lake`, `leanchecker-paranoid`, `nanoda_bin`, `con-leche`,
   `con-ron`, and `leanchecker` and lean4lean of v4.36.0 (`deploy/verify/environments`). Anyone who
   downloads the same release can compare each file's SHA-256 with `environment.tools`. QED's own
   builds are `qed-export`, `qed-modcheck`, and the two counted v4.33.1 kernels `qed-leanchecker`
   and `qed-lean4lean` (ADR 0022). Step 3 reproduces them.
3. **The source build.** The image's tag, `main-<UTC yyyymmddhhmmss>-<7-char commit>`, names the
   commit it was built from. With access to the source repository, check out that commit and
   run `scripts/build-image.sh verify <commit> <tag> load`. The script builds the same Dockerfile.
   For a local build, `cargo build --locked --release -p qed-verify` and `deploy/lean/build.sh`
   build QED's tools, `qed-leanchecker` among them. Build lean4lean from its pinned commit, with
   `deploy/lean/replay/lean4lean.patch` applied as `deploy/verify/Dockerfile` does, for
   `qed-lean4lean`. A witness then runs
   `qed-verify witness run` with an environment file for its machine (docs/verification.md,
   "Witnesses").

QED compares a witness's verdicts, export hashes and declaration digest. This checks agreement
on the observed outputs. The witness can build its own tools. Run pages link to the attestation
and provide reproduction commands for the subject (`reproduce` in
`crates/qed-web/src/pages/run.rs`).

## Consequences

- The image is about 7 GB unpacked: the two Lean toolchains (2.9 GB and 3.1 GB, measured on the
  same release tarballs unpacked), lean4lean and the two `qed-export` builds (about 0.24 GB each).
  A QED Lean node pulls it on its first use. CI and the Images workflow
  delete preinstalled software from the runner first (`scripts/free-runner-disk.sh`).
  With four toolchains it is now about 15 GB (docs/deployment.md, "Image size").
- An attestation's verify image changes only when the verifier's inputs change.
- While a release's hand-off fails (the owner steps in docs/deployment.md are not done), the last
  successful release stays old, and each release publishes the verify image again.
- `qed-worker` still carries a `qed-verify` of its own for local runs and the measuring shim. Runs
  through the Kubernetes executor record the verify image, never the worker's copy.
