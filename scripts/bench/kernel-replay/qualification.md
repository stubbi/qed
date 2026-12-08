# Qualify shared module imports on the library image

The earlier measurement in ADR 0026 used the Lean core toolchain alone.
This runner uses the actual source-built `v4.33.1-fc-9097e2f9` image.
It compiles ordinary Lean modules once and gives the same compiled bytes to
both verifier images. The legacy binary runs once per module. The capable
binary runs once for the entire list. Both kernels must pass and replay every
named module. The lean4lean declaration counts must agree.

## Run

Use a dedicated Linux amd64 runner with a local rootful Docker daemon, cgroup
v2 with `memory.peak`, runc and gVisor's `runsc` registered as Docker
runtimes. Use a runner with at least 10 GiB of available RAM and enough disk
for two verifier images, the library image and its extracted files (allow
several tens of GiB). Install Python 3.10+ and a C compiler with static libc.
Do not run this on a production node. The runner makes no changes to the
cluster and needs no credentials beyond the runner's existing image access.

Use the library digest published by the reviewed source-build workflow, a
verifier built before ADR 0026 (2125eba), and the candidate verifier built with
ADR 0026. The runner checks the library descriptor against the repository's
source pins, the verifier image revision labels, both Lean toolchain githashes,
and each kernel's shared-import capability. Use the normal image signature
checks for the published images before giving their digests to this runner.
For a candidate image built and loaded locally with `scripts/build-image.sh`,
pass its full content-addressed image ID (`docker image inspect --format
'{{.Id}}' IMAGE`). Tags are refused.

```sh
python3 scripts/bench/kernel-replay/qualify.py \
  --library "ghcr.io/stubbi/qed-env@sha256:<library digest>" \
  --before "ghcr.io/stubbi/qed-verify@sha256:<legacy digest>" \
  --after "sha256:<candidate local image ID>" \
  --runs 3 --out kernel-qualification
```

The placeholders are for the actual digests. The output directory must not
already exist. The verifier image must be at the exact candidate being
qualified, not a new build of an unrelated checkout. The script does not
publish images or run a deployment.

By default both runc and runsc are measured; `--runtime runc` can be used for
an intermediate native-only result. A native-only result is not a gVisor
qualification. `--runs 1` gives one pass through every case for a first check.
The default deadline is 1,800 seconds per measured step.

## Workloads

- One module importing Mathlib.
- Seven modules: six import Mathlib and the seventh imports all six. Its proof
  uses their theorems.
- Three independent run modules importing different branches of Mathlib
  (number theory, analysis and graph theory). Their library closures can
  share common imports. No claim is made that the core dependencies are
  disjoint.

These are ordinary valid inputs. They are not copies of `mo-327780` or the
Erdős 142 pair mentioned in ADR 0026. The exact generated source and compiled
file digests are saved.

Each measurement uses its own container with 2 CPU, 10 GiB of memory, no swap
and no network. The mounted library and compiled modules are read-only.
An unprivileged `wait4` helper records the exit status, elapsed time and
maximum RSS reported by each kernel process. The host measures the enclosing
container's peak cgroup memory. It checks the actual enforcing cgroup limits
instead of reading Docker's working set or guessing memory from RSS. The
container remains alive briefly after a completed step for that measurement.
If the cgroup cannot be located, the peak cannot be read, or the process is
killed before completion, the run cannot qualify. A partial peak remains in
the evidence, labelled incomplete. The step is stopped at its deadline.
The runs are sequential and alternate before/after order across repetitions.
The preparation of compiled modules may warm the filesystem cache; this is
not a cold-cache experiment.

## Evidence

`manifest.json` identifies the image references, IDs and revisions, kernel
binary hashes, library pins, runtime and host, and limits.
`results.jsonl` records every attempt, including nonzero exits, deadlines,
OOM indications, replayed modules, per-process RSS and times, and the cgroup
peak and whether it was complete. Each attempt has its own kernel log and
timing records. `summary.json` gives the median process wall time and maximum
RSS and cgroup peak across repetitions for each qualified before/after pair.
A missing record, failed check, memory fault, wrong replay coverage or
different declaration count fails qualification. Failed groups have no
speedup claim. The script returns nonzero if any selected group fails.

This measures Docker's native and gVisor runtimes on a Linux host. It does
not model the exact Kubernetes pod, its PVC, scheduler or resource overhead.
The cgroup evidence is for that Docker container, not a production pod. A
runner on which runsc keeps its processes outside the enforcing container
cgroup cannot qualify. The benchmark does not implement or test resource
fallback or qualify production runs; these remain separate requirements in
ADR 0026. Record actual runner results before making any claim about speed
or memory. Do not infer them from the core-only benchmark.
