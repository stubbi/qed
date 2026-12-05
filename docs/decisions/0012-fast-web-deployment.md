# ADR 0012: Reuse proven inputs and trusted compilation caches

Status: accepted, 5 December 2026.

## Context

The copper landing release took 1 hour 52 minutes from first push to the live
version. Its final PR CI took 23 minutes 41 seconds, main CI took 17 minutes
53 seconds, and image publication took 37 minutes 25 seconds. The final GitOps
artifact reached the site in 2 minutes 19 seconds. A missing dispatcher App grant
also required a hand-off retry. [Issue 82](https://github.com/stubbi/qed/issues/82)
tracks the measurements and the target of routine web delivery near five minutes.

Web changes rebuilt independent worker and verifier inputs. Cargo CI cached only
downloads, and Docker copied all sources before compiling dependencies. A second
main job then repeated that compilation without a reusable build cache.

## Decision

Keep the full Rust and pipeline checks and the five required CI jobs. Reuse an
unchanged image check only after proving an exact ancestor's successful main CI
run and every required job. Only a complete diff confined to web source and
non-runtime documentation can reuse worker/verifier checks. Unknown paths, shared
inputs, malformed names and uncertain history take the full CI image path.
Crate manifests take the full path even inside qed-web: workspace binary selection
can unify their dependency features into the worker build.
Publication uses the last successful release as its baseline. A failed hand-off
cannot advance it. Retain the verifier's existing input rules for other releases.

Cache Cargo's compiled target alongside downloads with the existing pinned cache
actions. Separate restore and save: PRs restore; successful main pushes alone save.
Keys include the compiler, runner, lock file and workspace manifests. Cargo checks
source fingerprints and recompiles changed workspace crates.

Pin cargo-chef 0.1.78 and use its locked recipe/cook pattern in web and worker
Dockerfiles, with the same pinned Rust image, directory and compiler flags in every
stage. Cargo verifies registry checksums. The crate archive's published SHA-256 is
`ada7988681f22918824509059546e0f7bc937eef4f857e30e23d871fa2ef76fc`.
Source copying and release-specific arguments follow the dependency layer.
Web and worker use a fixed `SOURCE_DATE_EPOCH=0`. A commit-derived epoch changes
Docker's `WORKDIR` cache key and invalidates dependency layers across revisions.
The verifier retains its commit epoch. Image labels, embedded version and signatures
still identify the exact commit and release tag. Both policies remain reproducible.
The first measured repeat exposed this miss despite successful cache import; the
fix follows [Docker's cache rules](https://docs.docker.com/build/cache/invalidation/).
Cancel superseded CI on main as well as PRs. Its database and loaded images are
ephemeral; interrupted cache exports are disposable. CI cannot reach production
credentials or push packages. Keep state-changing publication and deployment jobs
uncancelled. A superseded domain-change CI held the first optimized main run for
almost five minutes before it was manually cancelled.

Use GitHub's branch-scoped BuildKit cache service v2, one scope per web/worker
image. This replaces the old prohibition on compiled caches. GitHub prevents main
from importing a PR's cache namespace. PRs import; main CI exports only after its
image smoke test succeeds. Images imports main's layers and never exports. This
also supports workflow_run's read-only cache access. Do not cache the large
multi-toolchain verifier image. Caches carry no secrets or runtime configuration.

A local Node action exposes only the masked job cache token and results URL to
buildx. It loads from a fresh checkout of the exact run revision; no preceding step
changes action files. Retain the workspace-relative reference while pinned
actionlint 1.7.12 rejects GitHub's newer self-repository syntax. Suppress only that
audit finding at the two references. It has no dependencies, rejects line breaks and echoes no credential value
outside the runner's masking command. The token stays out of arguments and cache
contents. Cache export is best effort and bounded to two minutes. Normal builds
work without cache credentials. GitHub's cache eviction may cause a cold build.

Before publication, a main-only production-environment job requests an installation
token with Actions write on stubbi/cloud alone. It checks out and executes no
repository code. A missing grant stops publication before compilation. The actual
hand-off obtains a fresh token and retains the same boundary. The owner explicitly
authorized updating the existing App's Actions grant; no secret or repository
scope changed.

## Consequences

This changes reuse policy, not the verdict, signing or GitOps trust boundaries.
Every published image still comes from the exact green main revision, passes its
smoke test, receives its SBOM and signature, and reaches production through a
verified digest pin. Baseline lookup failure costs work rather than skipping it.

The first build-policy release remains a full cold validation. Later web releases
must be timed through the public version endpoint before claiming the five-minute
target. Cache size and eviction are operational limits to measure in Actions.

Docker labels its GitHub cache backend experimental and recommends it for Actions
workloads. Its loss affects speed, so keep the uncached path. The dependency layer
pattern follows [cargo-chef](https://github.com/LukeMathWalker/cargo-chef).
Cache authentication and access restrictions follow
[Docker's documentation](https://docs.docker.com/build/cache/backends/gha/).
