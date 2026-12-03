# 0006: In production the step pod is the sandbox

Status: proposed, 3 Dec 2026.

## Context

ADR 0003 runs every step that executes a command in a sandbox of its own: bubblewrap on a
developer's or a witness's machine (`--sandbox bwrap`), and one pod per step in production
(`KubeExecutor`, `crates/qed-worker/src/kube/`). Step pods run under gVisor (RuntimeClass
`gvisor-qed`, runsc release 20261012.0 on the QED Lean pool), as uid 65534 with every capability
dropped, no privilege escalation, a read-only root file system and Pod Security `restricted`.

Two documents said more than that. docs/architecture.md said the build runs "under gVisor and
bubblewrap", and stubbi/cloud lists "bubblewrap works under this runsc release" as a check before
activation (deploy/apps/qed/README.md, "To check before activation", item 1). The code never ran
bubblewrap in a pod: `KubeExecutor` starts each step's command directly, and `lake comparator` runs
with `--inadvisably-no-sandbox` everywhere, because QED gives it two exports and runs no code of the
submission in that step.

`qed-verify --sandbox bwrap` needs root: it starts bubblewrap without a user namespace and drops to
uid 65534 with `setpriv`. Pod Security `restricted` forbids root. The open question was whether
bubblewrap could add a layer inside a pod without root, under the cluster's runsc.

### Measured

On 3 Dec 2026, with runsc release-20261012.0, the cluster's pin. Its archive matched both the
SHA-512 in stubbi/cloud's `install-gvisor.sh` and the `gvisor.tar.bz2.sha512` that gVisor's release
bucket publishes beside it. The OCI bundle was shaped like a step pod: uid and gid 65534 with group
65534 added (the pod's `fsGroup`), no capabilities, `noNewPrivileges`, a read-only root, containerd's
masked and read-only paths, a 4 GiB tmpfs at `/tmp`, and the seccomp profile that containerd's
RuntimeDefault gives a container without capabilities. The profile was transcribed from
`contrib/seccomp/seccomp_default.go` of k3s-io/containerd `v2.3.4-k3s1.36`, the containerd of the
cluster's k3s `v1.36.5+k3s1`. bubblewrap 0.9.0 ran as uid 65534.

| Check | Result |
| --- | --- |
| The pod's seccomp profile, with runsc configured as on the cluster (no `--oci-seccomp`) | Not applied. runsc logs `Seccomp spec is being ignored because oci-seccomp is disabled`, and `/proc/self/status` shows `Seccomp: 0` |
| bubblewrap with user, pid, ipc, uts, cgroup and mount namespaces | Works. `--disable-userns` refuses a nested user namespace |
| bubblewrap `--unshare-net` | Fails: `bwrap: loopback: Failed RTM_NEWADDR: No such file or directory` |
| bubblewrap with the profile applied (runsc `--oci-seccomp`) | Fails: `No permissions to create new namespace`. The profile refuses `clone` with namespace flags, and `unshare`, without `CAP_SYS_ADMIN` |
| `qed-verify`'s bubblewrap command line (`local::bwrap_argv`) | Fails at `setpriv`: `setgroups failed: Operation not permitted` |
| The demo project's `build:project` (`lake build`) under that command line without `setpriv` and `--unshare-net` | Builds; the modules belong to uid 65534 |
| The user namespace bubblewrap makes | `/proc/self/uid_map` reads `65534 0 1`, and root's files show as owned by 65534 inside it. A root file with mode 0600 stays unreadable, a root directory stays unwritable, and `chmod` on it is refused |
| The demo project (v4.36.0, six kernels), `qed-verify run --sandbox none` in the bundle | pass, 11 steps, 36 s |
| The same with the profile applied | pass |
| The corpus's good pair on v4.36.0 and on v4.33.1, the same way | pass on both. `lake comparator` ran and counted on v4.36.0. On v4.33.1 `leanchecker` took 22 s and lean4lean 15 s, each under 1 GB |
| The good pair through `KubeExecutor`, each step Job in a runsc sandbox of its own built from the Job's pod spec (`QED_FAKE_CLUSTER_RUNSC`, `kube/tests.rs`) | pass on both toolchains: 27 Jobs each, for 11 steps on v4.36.0 and 12 on v4.33.1. Every build, export, kernel and comparator step ran as uid 65534 with only the pod's `subPath` mounts and no network |
| The other 14 tests of the executor, the same way | pass, among them a write to a read-only mount and an output over its limit |

What differed from a pod: the root file system was the test machine's Ubuntu 24.04, not the verify
image, which has no bubblewrap. runsc ran directly with `--ignore-cgroups`, not through containerd
and the kubelet, so there was no memory limit and no pause container. The network was an empty
namespace with only a loopback interface, where a pod has its interface and the NetworkPolicy, so
no step fetched over the network. In the runs through `qed-verify run` one container ran every
step with the whole work directory writable; the runs through `KubeExecutor` gave each step its
pod's mounts. `collect` Jobs ran in the test process with memory staging, not in a sandbox. The
machine was a Firecracker VM with Linux 6.18, on gVisor's default systrap platform.

## Decision

1. In production the step pod is the sandbox. No step runs bubblewrap inside its pod, and the verify
   image does not contain it. A step runs its command as it would with `--sandbox none`, and the
   record names the pod's isolation (`job:gvisor-qed`).
2. `--sandbox bwrap` stays the sandbox of local runs and witnesses, and keeps needing root. No
   rootless variant is added.
3. `lake comparator` keeps `--inadvisably-no-sandbox`. Its step reads two exports and runs no code
   of the submission.

A pair runs in the cluster as every run does: the worker writes the challenge and the solution
(`fetch:inputs`), then each of `build:challenge:<module>`, `export:challenge`, `build:solution`,
`export:solution`, every kernel and `compare:comparator` is a Job of its own on the run's volume,
with `collect` Jobs moving files in and out; `analyze` and `seal` run in the worker. The comparator's
own sandbox exists to keep a solution's build away from the comparison. Here the builds ran in
earlier pods, and the comparator's pod sees only the two exports, its configuration and a `/tmp`.

### The two sandboxes side by side

| Property | `--sandbox bwrap` on a machine | A step pod |
| --- | --- | --- |
| Processes | pid, ipc and uts namespaces of its own | a gVisor sandbox of its own |
| User | `setpriv` to 65534: no capabilities, empty bounding set, `no_new_privs` | `runAsUser` 65534: capabilities dropped, no privilege escalation |
| Root file system | the host's, read-only; `/home`, `/root`, `/tmp`, `/run` and `/var/tmp` empty | the verify image's, read-only; `/tmp` an `emptyDir` |
| Writable | the directories the step names | the step's `subPath` mounts of the run's volume, and `/tmp` |
| Network | a namespace of its own: loopback only, or slirp4netns for a fetch | the pod's interface. NetworkPolicy lets build and replay pods reach nothing, and fetch pods only DNS and port 443 of named hosts |
| Memory | no limit | the pod's limit, requested at the limit |
| End of the step | the pid namespace dies with bubblewrap | the pod ends when the container's first process ends, or at `activeDeadlineSeconds` |
| Kernel the step talks to | the host's | gVisor's sentry |

## Consequences

- Nothing inside a pod separates the step from the sentry. bubblewrap would not have added a layer
  against an escape: under gVisor its namespaces are implemented by the same sentry, and using them
  makes more of the sentry's code reachable. It would only separate processes of one step from each
  other, and a step pod holds nothing but that step.
- That a build or replay step has no network rests on the NetworkPolicy, which keys on the label
  `qed.so/step` that the worker sets and the admission policy requires. In a local run it rests on
  the absence of an interface. A runsc handler with `network = "none"` for build and replay pods
  would make it structural; that is a change in stubbi/cloud and is not needed to go live.
- bubblewrap in a pod would work only while runsc ignores the pod's seccomp profile. Turning on
  `--oci-seccomp`, a hardening the cluster could adopt, would break it. The step pods do not depend
  on it: the demo project passed with the profile applied.
- stubbi/cloud's item 1 under "To check before activation" is answered: bubblewrap is neither needed
  nor used in a pod. Item 2, a Mathlib build and replay under runsc within the step's memory limit,
  stays open.
- After a gVisor upgrade, run the executor's tests with `QED_FAKE_CLUSTER_RUNSC` pointing at the new
  runsc and `QED_TEST_ENV` at each toolchain's environment. The bundle generator and the commands
  of the other checks are in the pull request that adds this record.
