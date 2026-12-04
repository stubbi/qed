# 0007: The verify image runs on Debian as uid 65534 and is released when its inputs change

Status: proposed, 3 Dec 2026. Visibility decided by the owner, 3 Dec 2026: private.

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
   manifests and lock file, `crates/qed-core`, `crates/qed-source`, `crates/qed-verify`,
   `migrations`, `deploy/verify`, `deploy/lean`, `.dockerignore` and `scripts/build-image.sh`). `scripts/release-images.sh`
   decides. With no successful release recorded, records it cannot read, or a recorded commit that
   is not an ancestor, it publishes the image. A run started by hand follows the same rule. The
   hand-off sends exactly the images the release published.
4. Nothing else departs from AGENTS.md. The image holds no secret, its build context is what
   `.dockerignore` lets in, and it is signed and attested like the others.
5. The image stays private, like `qed-web` and `qed-worker`. Step and `collect` pods name the
   Secret `QED_VERIFY_PULL_SECRET` gives in `imagePullSecrets` (`pod_spec` in
   `crates/qed-worker/src/kube/spec.rs`); unset, they name none. The worker does not start when
   the value is not a Kubernetes Secret name. Only the kubelet uses the Secret: no volume,
   environment variable or container of the pod holds it, and step pods still mount no service
   account token.

`test_pipeline.py` lists this departure (`RUNTIMES`) with this record; another image cannot take it
without a record of its own. It also checks that `VERIFY_PATHS` covers the verifier's workspace
crates and fails when one of them gains an untracked workspace dependency.

## Visibility: private

This record recommended a public image. The owner decided to keep `ghcr.io/stubbi/qed-verify`
private. Pulling it then takes a credential:

- stubbi/cloud adds a `kubernetes.io/dockerconfigjson` Secret to namespace `qed-verify` from a
  1Password item, raises the namespace's quota from `secrets: '0'` to `'1'`, and sets
  `QED_VERIFY_PULL_SECRET` on the worker to the Secret's name. Its admission policy can also
  require that `imagePullSecrets` names that Secret and no other.
- The worker's own pod, in namespace `qed`, pulls the image for its read-only mount of `/opt`
  (ADR 0008) with the `ghcr-pull` Secret it names already.
- Without the Secret, a step pod cannot pull the image. It waits in `ImagePullBackOff` until its
  Job's deadline, ten minutes past the step's time limit, and the step faults with the reason
  "time limit" (`start_failure` in `crates/qed-worker/src/kube/cluster.rs` gives image pulls
  time).

### Reproducing a verdict without the image

Three things are public, and none needs the image:

1. **The attestation's recorded inputs.** `/v/<id>/attestation.json` and the log's public mirror
   hold the subject's file hashes, or its repository and commit; the toolchain and `lean_githash`;
   the SHA-256 of every tool that ran (`environment.tools`: `lean`, `qed-export`, each kernel, and
   `lake` for the comparator); each step's command line, image digest and verdict; and the SHA-256
   of each export and of the reference table.
2. **The published digests.** The toolchains come from Lean's release tarballs, which the
   Dockerfile checks by SHA-256. In the core environments every tool except `qed-export` and the
   v4.33.1 build of lean4lean is a file of those tarballs: `lean`, `lake`, `leanchecker`,
   `leanchecker-paranoid`, `nanoda_bin`, `con-leche`, `con-ron`, and lean4lean of v4.36.0
   (`deploy/verify/environments`). Anyone who downloads the same release can compare each file's
   SHA-256 with `environment.tools`.
3. **The source build.** The image's tag, `main-<UTC yyyymmddhhmmss>-<7-char commit>`, names the
   commit it was built from. At that commit, `scripts/build-image.sh verify <commit> <tag> load`
   builds the same Dockerfile. Without Docker, `cargo build --locked --release -p qed-verify` and
   `deploy/lean/build.sh` build the two programs QED wrote, and lean4lean builds from its pinned
   commit. A witness then runs `qed-verify witness run` with an environment file for its own
   machine, and QED compares the two runs (docs/verification.md, "Witnesses").

QED compares a witness's run step by step and hash by hash: each verdict, each export, the
declaration digest. Agreement therefore does not need identical binaries. Not checked: whether a
rebuild gives the same image digest, or the same bytes of `qed-export` and lean4lean.

"Evidence anyone can check" (AGENTS.md, principle 4) stays true. The attestation, the signed log
and its Rekor anchors need no image. The reproduction commands on a run's page use Lean's release
and the project's repository (`reproduce` in `crates/qed-web/src/pages/run.rs`).

### What a private image costs

- Nobody outside QED can run the exact bytes an attestation names. A witness's `qed-verify`,
  `qed-export` and v4.33.1 lean4lean are its own builds, and their hashes may differ from QED's.
  Agreement then rests on outputs and verdicts.
- The signature and the SBOM attestation are stored with the image in its package, so they are
  private too. An outsider cannot run `cosign verify` on the image an attestation names.
- While stubbi/qed is private, only people with access to it can build from source. Until the
  repository is public, others can check the log, the seals, the toolchain and kernel hashes, and
  Lean's own checker on a project. They cannot run QED's pipeline.
- A registry credential sits in `qed-verify`, the namespace where submitted code runs. No pod there
  can read it. The kubelet of each QED Lean node fetches it, so code that escapes gVisor onto a node
  can reach it. The `ghcr-pull` item reads every package of the account (docs/deployment.md, owner
  step 5). The credential for `qed-verify` should read no more than ghcr.io requires.
- stubbi/cloud carries one Secret, a quota change and a worker setting that a public image would not
  need.

## Consequences

- The image is about 7 GB unpacked: the two Lean toolchains (2.9 GB and 3.1 GB, measured on the
  same release tarballs unpacked), lean4lean and the two `qed-export` builds (about 0.24 GB each).
  A QED Lean node pulls it once after it boots, with the pull secret. CI and the Images workflow
  delete preinstalled software from the runner first (`scripts/free-runner-disk.sh`).
- An attestation's verify image changes only when the verifier's inputs change.
- While a release's hand-off fails (the owner steps in docs/deployment.md are not done), the last
  successful release stays old, and each release publishes the verify image again.
- `qed-worker` still carries a `qed-verify` of its own for local runs and the measuring shim. Runs
  through the Kubernetes executor record the verify image, never the worker's copy.
