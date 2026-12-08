# Qualify shared module imports on the library image

The earlier measurement in ADR 0026 used the Lean core toolchain alone.
This runner uses the actual source-built `v4.33.1-fc-9097e2f9` image.
It compiles ordinary Lean modules once and gives the same compiled bytes to
both verifier images. Each fixture runs in three modes:

- `before`: the legacy binary once per module.
- `candidate-per-module`: the capable binary once per module, as the default-off
  rollout uses it.
- `after`: the same capable binary once for the entire list.

All modes use the same compiled inputs, isolation and limits. Each kernel must
exit successfully and replay every named module. The two singleton loops must
replay in input order; the shared process must replay the exact reverse order,
as both programs' target list inserts each new module first. For lean4lean, the
ordered per-module declaration counts must match between singleton loops and
sum to the shared process's count. Leanchecker does not report declaration counts;
its replay coverage and exit status are compared.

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
The runs are sequential and rotate the three modes across repetitions.
The preparation of compiled modules may warm the filesystem cache; this is
not a cold-cache experiment.

## Evidence

`manifest.json` identifies the image references, IDs and revisions, kernel
binary hashes, library pins, runtime and host, and limits.
`results.jsonl` records every attempt, including nonzero exits, deadlines,
OOM indications, replayed modules, per-process RSS and times, and the cgroup
peak and whether it was complete. Each attempt has its own kernel log and
timing records. `summary.json` gives the median process wall time and maximum
RSS and cgroup peak across repetitions for each qualified three-mode group.
A missing mode or record, failed check, memory fault, wrong replay order or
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

## GitHub-hosted runner

The verifier image job runs this benchmark after the existing build and
smoke check when a pull request changes the replay implementation or
`scripts/bench/kernel-replay/`, and the verifier image needed rebuilding.
It takes the candidate from Docker's local store by image ID, checks the
revision against the pull request's merge commit, removes the disposable
BuildKit builder to make disk room, and verifies the published images with
their normal signed main workflow identities.

The baseline is the deployed `2125eba` verifier
(`sha256:5a0d83d1a5fa05c0f031a4b4f230f1d19c5a5a0c902ffb2f6b9d7aa2c3187d4b`).
The library is the existing source-built image
(`sha256:55057dd838ca4ad97a4743b55655f3c0084e1267a05ed02a78465b0f01e723e6`).
The job installs the same pinned gVisor archive as the import benchmark.
It measures one repetition per case in all three modes, with a 600 second
deadline for each measured mode.
The job summary and `kernel-qualification` artifact carry completed and
failed attempts. Unrelated PRs and main pushes do not pull the library.
The runner has no publishing permission and logs in to no registry.
This smaller qualification does not replace the production step limit test,
the actual pair inputs or the exact pod measurements in ADR 0026.

### Host descriptor limits

Hosted run 47984892749 reached all replay cases. Both kernels passed the native
cases and the independent-import gVisor cases. Both legacy and shared kernels
failed broad Mathlib imports under gVisor. Some errors said a module file did
not exist; others explicitly reported `Too many open files` on
`Stalks.olean.server` and `PresheafedSpace.ir`. The broad gVisor cases did not
qualify.

The guest's OCI nofile limit does not set the host Sentry or Gofer limit. In
the pinned gVisor release, `--fdlimit` defaults to -1 (inherited host limits).
On the disposable hosted runner, `hosted-runtime.sh` records the actual
dockerd/containerd process limits and system FD budget before and after
configuration. It raises a service limit only when its measured limit is
below 1,048,576, and registers runsc with the finite host
`--fdlimit=1048576`. The guest limit is still explicitly 1,048,576.
Nothing changes in the production runtime.

The hosted benchmark uses `--fd-diagnostics`. The file probe hashes the exact
reported parts on the host, in runc and in runsc. Every replay records its
actual guest limits. After the measured runs, two additional broad gVisor
replays sample the actual containerd shim, Sentry and any Gofer processes
from the sandbox cgroup and matching shim. Their process limits and
sampled descriptor high-water counts are in `fd-diagnostic.json` and the
`fd-replay-*/host-fd-samples.jsonl` files. An unobserved Gofer is labelled as
such. These replays are not used for latency comparisons, because counting
host descriptors can take time. A missing limit or mismatched file hash
fails qualification. The original broad import workload, memory and CPU
limits and sandbox protections stay unchanged. No result yet establishes
whether the hosted limit change resolves the failure.
