# Resource profile of the steps of a Lean pair

This harness measures build, export, module check, both counted module kernels and comparator.
It uses actual signed QED images and two small ordinary Lean modules. Each module imports
`Mathlib` and proves Lagrange's four-square theorem with `Nat.sum_four_squares` from the pinned
Mathlib source. The pair uses the same theorem name in two independent modules. There is no
submission data and no `sorry`. Each export uses QED's normal exporter and all 33 comparator
primitives, including the transitive proof closure and declaration descriptions. The comparator
reads the two full generated exports as a same-name pair, so no export is fabricated or renamed.

## Run on a disposable Linux host

The `Pair step profile` pull request workflow runs this benchmark when this directory or its
workflow changes. It uses public signed images, two repetitions for each runtime, alternating the control order, a fresh
ubuntu-24.04 runner and read-only repository permissions. It attaches the evidence and a table
of attempted steps even when a check fails. This job does not build or publish an image and is
separate from the release gate. To repeat it independently, follow the setup below.

Use Linux amd64, Docker with local cgroup v2 and readable `memory.peak`, at least two available
CPUs and 10 GiB of RAM, enough disk for both images and the extracted library, Python 3.11+, Git,
Cosign, and a C compiler with static libc. A hosted runner after the kernel-replay qualification
can reuse its installed `runsc` runtime and pinned Cosign. Do not run this on a production node.

For a native-only run, use `--runtime runc`. To measure both native and gVisor (the default),
Docker must register `runsc` from the exact 20261012.0 release pinned in `gvisor-imports/common.py`.
The hosted workflow uses the same `gvisor-imports/hosted-runtime.sh` helper as kernel-replay
qualification. It installs the complete checksum-verified runtime, configures finite FD limits
and records the before and after daemon limits. For a separate disposable Linux host outside
GitHub Actions, obtain the pinned complete runtime bundle and register it:

```sh
runtime=/usr/local/lib/qed-profile-gvisor
archive=$(mktemp)
curl -fsSL -o "$archive" https://storage.googleapis.com/gvisor/releases/release/20261012.0/x86_64/gvisor.tar.zstd
printf '%s  %s\n' ce2e1aeb853c104e854dea6644333a1dba0fbc9dd1646af97e1d013fdf810da6d4176dd96f2139d7b055e5382117c0d7c4567ebd64ed9bef47fdd15f80fd67ab "$archive" | sha512sum -c -
sudo install -d -m 0755 "$runtime"
sudo tar --zstd -xf "$archive" -C "$runtime"
rm "$archive"
# Keep gvisor-bin beside runsc. The release's Sentry and gofer are separate executables.
"$runtime/runsc" --version
sudo docker info --format '{{json .Runtimes}}'
```

Use the existing qualification job's Docker runtime configuration, or add the following entry
under `runtimes` in `/etc/docker/daemon.json` without replacing other settings, then restart
Docker on that disposable host. Configure host Docker and containerd service file-descriptor
limits to at least 1,048,576, and verify the running services inherited them:

```json
{"runsc":{"path":"/usr/local/lib/qed-profile-gvisor/runsc","runtimeArgs":["--platform=systrap","--fdlimit=1048576"]}}
```

From a clean repository checkout, provide the registry digest and full signing commit of each
image. The example below uses the verifier and repacked library signed for the production pair at the time of this experiment. For later measurements, use the exact qualifying immutable pins. The harness accepts the original nine-directory library
or the signed one-directory repack and uses the import order of the image's manifest.
For ADR 0033's exact resumed candidate, pass the actual successful qualification workflow's
signing SHA as `--library-commit` and its original OCI revision as
`--library-build-commit fcec8c6f47d25c462e084820823b75a17adbb546`. The signed digest and
source-image provenance must match the reviewed resumed candidate. Ordinary images must still
match their signing commit. The profiler records both identities; an unsigned candidate never
qualifies.

```sh
python3 scripts/bench/step-profile/profile.py \
  --verify ghcr.io/stubbi/qed-verify@sha256:a0e8853863e28e16fc32d9ba3212a56eff216278df47468ff226f5b4b8227b4b \
  --verify-commit 7a8b18d48dcd9050ef6ed9d91358210415bf4041 \
  --library ghcr.io/stubbi/qed-env@sha256:ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef \
  --library-commit 55f022f036bfcff6ed32034c968fa2e20ec6e16d \
  --library-build-commit fcec8c6f47d25c462e084820823b75a17adbb546 \
  --runs 2 --timeout 600 --measure-compression --measure-import-deltas --out "$RUNNER_TEMP/step-profile"
```

No Docker login is needed for the public images. Cosign verifies the exact signing workflow,
main branch and commit before pulling. The image label, Linux amd64 platform, Lean Git hash,
reviewed library source pins and verifier tool paths are checked. No network or credentials
enter a measured step. The native and gVisor workloads have the same limits: 2 CPU, 10 GiB RAM,
no swap, a read-only root and library, uid 65534, dropped capabilities, only writable temporary
and output directories, and a fresh container for every step. The host checks the limits in
`cpu.max`, `memory.max`, and `memory.swap.max` of the enforcing container cgroup. It reads that
cgroup's exact `memory.peak` and `memory.events` after the command exits and before the
container is removed. The child command's monotonic wall time and RSS come from `wait4`; the
host also records wall time from Docker start to the final sample and the cgroup CPU accounting.

## Matched import and proof controls

With `--measure-import-deltas`, each runtime measures the original ordinary pair and
the following separate processes under the same runtime, limits and toolchain.

- Each build gets an import-only control: the same source module name, source and output
  paths, import stanza, flags and library. Its separate source directory differs from the
  real build's input tree only in that module's theorem text. The control's compiled
  bytes never become an input to the real proof.
- Each full export has an otherwise identical command without `--describe-out`. Both
  read the same compiled proof module, include the same primitives and produce the
  same NDJSON bytes and SHA-256, or the comparison fails. The duration difference is
  a proxy for declaration-description work, not an internal profiler interval.
  An additional export of each import-only compiled module keeps the primitive
  export and description work. It has no theorem's transitive proof export.
- The two counted kernels each run the original singleton-process commands, the
  shared full-pair command and the identical shared command on the two import-only
  compiled modules. Require the signed verifier descriptor's shared capability.
  The control modules pass the module check before shared replay; a failed control
  remains evidence and does not count as a successful replay measurement.

The first repetition runs controls before their corresponding proof processes where
dependencies permit; the second reverses this order. The singleton-process baseline
still precedes the shared trials. The output records the order, actual commands,
compiled and export hashes, description hashes and the second full/no-description
comparison result. No host cache is flushed. Each process has its own enforcing cgroup.
These are matched workload measurements, not direct instrumentation of import,
elaboration, serialization or individual kernel phases. A difference in wall times
also includes different output writes, and cache state can differ. Do not subtract
them and call the result exact Lean CPU time. A later instrumented tool would be needed
to measure those internal intervals. The fixture differs from a real production pair.

## Optional export compression measurement

`--measure-compression` measures gzip level 1 of each complete generated export on the host,
separately from step timing. It uses the standard-library codec, records the compressed byte
count, compression wall time and decompression plus hash-check wall time, verifies the decoded
byte count and SHA-256 against the original export, then discards the temporary gzip file.
The hosted PR job requests it. A failed roundtrip or codec error marks the compression measurement
invalid and makes the requested profile fail, while retaining step timings. The measurement is
native host CPU and file I/O without the step cgroup limit. It includes no network, object store,
archive framing or transfer, and does not estimate production savings or change QED's protocol.

## Evidence and interpretation

Keep the complete output directory as a CI artifact. `inputs.json` names the image digests,
full commits, selected runtime and machine. `steps.jsonl` has one record per attempted step,
including the command, its exit status, exact-peak flag, child wall/RSS, enforcing cgroup peak,
OOM counters, CPU accounting and error. Each step has its raw stdout/stderr, process timing,
compiled output or full export. Exports have byte counts and SHA-256 hashes. The harness exits
nonzero if any step fails, times out, lacks a final peak, or produces missing or inconsistent
output. A failed comparator may reflect v4.36 versus v4.33 kernel compatibility; its elapsed time
and peak remain evidence of that attempt, not a successful comparator measurement.

Compare successful steps only, on the same machine and with the same inputs. Repeat the run for
variance and report the generated exports' sizes. Report this fixture's actual generated export sizes and compare them with
the 70 to 96 MB examples described in ADR 0024 before treating its comparator peak as representative. A substantially smaller or larger export has different costs.
The whole Mathlib import relies on the high open-file limit, as in the kernel-replay qualification. Each step records the actual guest soft
and hard limits and refuses to measure if either differs from 1,048,576.
Page caches are not flushed; the runtimes alternate order across repetitions. These measurements
do not include Kubernetes scheduling, image pulling, collect Jobs, transfer, staging volume I/O,
or the trusted analysis. The Docker gVisor setup is not a containerd pod and need not charge
runtime helpers in the same way as production. No resource setting should change on this evidence
alone. The production gate remains measured cgroup peaks and completed canaries on the actual
step runtime.
