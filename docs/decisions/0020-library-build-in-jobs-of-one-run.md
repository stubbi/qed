# 0020: Build a library image in jobs of one run

Status: proposed, 7 Dec 2026. Amends ADR 0019 (where and how the Library images workflow builds);
keeps ADR 0005 and ADR 0008: every compiled module is QED's own build from source, offline, in the
signed workflow.

## Context

The first source build of `v4.33.1-fc-9097e2f9` runs as one job on a GitHub-hosted `ubuntu-24.04`
runner with 4 vCPU. It builds Mathlib (8,311 modules) and then Formal Conjectures (about 2,190
modules) and takes about 5 to 5.5 hours. The job ends at 350 minutes. A slower runner or a larger
pin fails the build after hours, with nothing to show for them.

Formal Conjectures waits for all of Mathlib: every problem module imports `FormalConjecturesUtil`,
which imports `Mathlib`. The 1,901 problem modules under `FormalConjectures/` at the pinned commit
import only that base, and 68 of them also import other problem modules. Their import graph has 1,540
connected groups; the largest holds 324 modules, the next 3. Once the base is built, the groups can
build on separate runners.

## Decision

The `Library images` workflow builds in three jobs of one run, on fresh hosted runners, and passes
files between them only as artifacts of that run (`actions/upload-artifact` and
`actions/download-artifact`, pinned by commit, kept 1 day):

1. `mathlib`, the base. The release gate (`scripts/check-merged-pr.sh`), then the fetch, the one
   step with a network. Then offline: ProofWidgets' JavaScript, the default targets
   `FormalConjecturesForMathlib` and `FormalConjecturesUtil` (with them Mathlib and every other
   package), and every module outside `FormalConjectures/` that a problem module imports. It
   uploads `/opt/env/<id>` as one zstd tar archive that keeps owners, modes and modification times
   to the nanosecond.
2. `fc`, six shards. Each restores the base at `/opt/env/<id>`, builds its share of the problem
   modules offline and uploads only the outputs of those modules.
3. `publish`. It restores the base, checks every shard archive and unpacks it, and runs the final
   checks offline: `lake --no-cache --no-build build` passes, a full `lake --no-cache build` then
   writes no file, the manifest is unchanged, and `library.json` is written as before. It builds the
   `FROM scratch` image from that directory with buildx (same labels, tag scheme and zstd layers),
   pushes it and signs it with `scripts/sign-library-image.sh`.

How the split and the checks work:

- `scripts/library-shards.py` reads the header of each problem module (Lean's grammar:
  `[module] [prelude]`, then `[public] [meta] import [all] <name>`), puts modules that import each
  other in one group, and gives whole groups to shards, largest first, each to the shard with the
  fewest modules so far. The split depends only on the sources, so every job computes the same one.
  Six shards hold 324, 316, 316, 315, 315 and 315 modules; more shards would not shorten the
  longest, which holds the largest group.
- A shard records every path of the workspace before its build. Afterwards it refuses any change
  or removal, and any new path that is not a directory or a regular file of the build user under
  `.lake/build/lib/lean/FormalConjectures/` or `.lake/build/ir/FormalConjectures/`. Each new file
  must be `<module>.<ext>` of one of the shard's own modules, and each of its modules must have an
  `.olean`. Only those files go into its archive. Lake runs `git diff` in every package; on a
  restored workspace Git compares only size and modification time, so the packages' indexes stay
  as the base wrote them.
- `publish` checks every member of every archive by the same rule, refuses a file that comes twice
  or that the base already has, and unpacks with tar's `--keep-old-files`.
- The recipe's scripts run in the signed verifier image by digest with `docker run`, as
  `65534:65534`, with `--cap-drop ALL`, at `/opt/env/<id>`, and with `--network=none` for every
  phase but the fetch. Node.js is downloaded on the runner, checked against its SHA-256 before it is
  unpacked, and mounted read-only for the fetch and the base only. It is outside `/opt/env`, so it
  is not in the image.
- `mathlib` reads what the gate needs (contents, actions, pull requests, deployments). `fc` reads
  contents only. `publish` alone may write packages and request an OIDC token. The signature still
  names `library-images.yaml@refs/heads/main` and the commit.

## Why this keeps the trust model

- The modules are QED's own build from the reviewed recipe, as before. Every job checks out the
  same commit of main (`github.sha`) that the gate judged in the first job and runs the scripts of
  that commit. Every job checks the verifier's signature before it runs it.
- State moves only through artifacts of the same run. Only the run's own jobs write them: the
  upload steps run after the build container has exited, and the containers get no token. Nothing
  comes from another run: no `actions/cache`, no registry build cache, no Lake or Mathlib cache.
- Building in parts does not widen what a build can touch. In one job, any module of the pinned
  sources could already write anywhere in the workspace. Now the code of a problem module reaches
  only the outputs of its own shard, and both the shard and `publish` check them.
- The final offline check proves that the base and the shards together are the whole default
  build: anything missing or out of date fails the run before anything is pushed.

## Timing

Before, measured: about 5 to 5.5 hours in one job, 20 to 50 minutes short of the limit, with the
problem modules waiting for all of Mathlib.

After, estimated and not yet measured:

- `mathlib`: the single job without the 1,901 problem modules, plus about 10 minutes to pack and
  upload the workspace. The problem modules are 18 percent of all modules; if they took that share
  of the time, about one hour, the base takes 4.3 to 4.7 hours, 70 to 95 minutes under the limit.
- each shard: about 320 modules plus restoring the base and pulling the verifier, 20 to 40 minutes.
- `publish`: restoring, checking, building, pushing and signing, 30 to 60 minutes.

The wall time stays about the same or grows, to 5 to 6.5 hours. What changes is that no job comes
near its limit, and that a failed shard or `publish` job can be re-run without rebuilding the base
(not yet tried).

## Consequences

- One build uses eight runners. The base archive (several GB, size not yet measured) is uploaded
  once and downloaded seven times.
- If the base job comes near its limit, the next step is a larger runner (ADR 0008, section 5) or a
  split of Mathlib itself, chosen after the first measurement.
- `build.sh` has three phases (`base`, `shard`, `final`) and `inputs.sh` names `BASE_TARGETS` and
  `SHARD_DIR`. A recipe whose default targets include a module that imports every problem module
  would need `publish` to build that module; this recipe has none (the library's glob
  `FormalConjectures.+` has no root module).
- `deploy/environment/Dockerfile` copies the checked directory, passed as the build context
  `library`, and nothing else; the main build context is an empty directory.
