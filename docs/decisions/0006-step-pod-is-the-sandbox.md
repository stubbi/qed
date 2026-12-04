# 0006 Production verification runs in step pods

Status: proposed, 3 Dec 2026. Records the sandbox used in production.

## Context

[ADR 0003](0003-verification.md) gives each verifier command its own sandbox.
Local runs and witnesses use `--sandbox bwrap` on Linux. The launcher starts
as root and uses `setpriv` to run the command as uid 65534. In Kubernetes,
`KubeExecutor` runs each command in a Job under the `gvisor-qed` RuntimeClass.
The verifier image runs as uid 65534 and contains no bubblewrap
([ADR 0007](0007-verify-image-runtime.md)).

The architecture previously described both sandboxes around each production
build. The experiment below checked whether a rootless bubblewrap could run
inside those pods with the pinned runtime.

## Decision

The step pod is the production sandbox. `KubeExecutor` starts the command
inside that pod and records `job:gvisor-qed` in the attestation. The pod
has a read-only root, no service account token, no capabilities and no
privilege escalation. The verifier image is public. When a deployment
configures a pull Secret, only the kubelet uses it. The container sees its
working mounts and `/tmp`. Cilium enforces egress policy using the step label
required by admission. Build and replay pods have no egress.

Local runs and witnesses continue to use `--sandbox bwrap`. On both paths,
`lake comparator` uses `--inadvisably-no-sandbox` because QED runs it in its
own sandbox with inputs from the completed build and export steps. The
comparator reads the exports and its configuration and can write temporary
files. The measured profile decides whether its verdict counts.

The worker reads the measured core profiles and reference files from `/opt`
in the verifier image ([ADR 0008](0008-environment-images.md)). On v4.36.0
six kernels check the export and the comparator counts for pairs. On v4.33.1
`qed-modcheck` checks module names and constants before the two counted
kernels replay the import closure. The newer kernels and comparator are
advisory on that profile. These rules are the same for both executors.

| Property | Local bubblewrap | Production step pod |
| --- | --- | --- |
| Command identity | `setpriv` to uid 65534 | `runAsUser` 65534 and `fsGroup` 65534 |
| Root filesystem | Host root read-only with private directories covered | Verifier image read-only |
| Writable paths | The step's output mounts and scratch space | The step's writable claim mounts and `/tmp` |
| Network | Loopback only, or an outbound interface for fetch | Default deny, with egress to named hosts for fetch and collect |
| Memory | No per-step cgroup limit | Memory requested at the step's limit |
| Deadline | Local supervisor ends the sandbox | Kubernetes enforces the pod deadline |
| Kernel interface | The host kernel | gVisor's Sentry |

## Measurements on 3 Dec 2026

The runs used runsc release `20261012.0`, the `stubbi/cloud` pin at the time,
on a Firecracker VM with Linux 6.18 and gVisor's systrap platform. The release
archive's SHA-512 matched the installer pin and gVisor's release checksum.
The OCI bundle used uid and gid 65534, `noNewPrivileges`, empty capability
sets, a read-only Ubuntu 24.04 host root and a 4 GiB tmpfs at `/tmp`. The
seccomp profile was transcribed from containerd `v2.3.4-k3s1.36` in k3s
`v1.36.5+k3s1`.

| Check | Observed result |
| --- | --- |
| Containerd's `RuntimeDefault` profile with the runsc flags used in the cluster | `Seccomp: 0` inside the container. runsc reported that OCI seccomp was disabled |
| Rootless bubblewrap 0.9.0 under runsc | The user, pid, ipc, uts, cgroup and mount namespaces worked. `--unshare-net` failed when configuring loopback. With `--oci-seccomp`, namespace creation failed |
| The actual `qed-verify` local bubblewrap command | `setpriv` failed to set supplementary groups. The build worked after omitting `setpriv` and `--unshare-net` |
| Demo project, v4.36.0, one runsc sandbox using `qed-verify run --sandbox none` | Passed in 36 s with 11 steps. Passed with OCI seccomp enabled as well |
| Good pair, each `KubeExecutor` step in its own runsc sandbox with the step's volume mounts | Passed on both toolchains in the initial harness. The v4.36.0 run had 11 command steps and the v4.33.1 run had 12. Each used 27 Jobs |

The initial bundles used the test VM's filesystem and the profiles available
at the time. runsc ran directly with `--ignore-cgroups`. `collect` ran in the
fake cluster with in-memory staging. The results cover neither the current
verifier image nor containerd, kubelet, pod resource limits and cluster
network policy. The `RuntimeDefault` fields remain required by Pod Security.
The pinned handler's measured behavior depends on its runsc configuration.

## Rechecking the current image

The optional fake cluster harness now takes the root filesystem from the
verify image. The [operations guide](../operations.md#check-step-jobs-with-runsc)
shows how to run it with both core profiles after an image or runsc change.
Results for the updated harness against the current image are pending. The
Mathlib build and replay within the production pod limits is a separate
cluster check in `stubbi/cloud`.
