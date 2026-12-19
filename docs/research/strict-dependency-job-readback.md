# Exact main Job readback for the private dependency pilot

Status: held, default off. Only a trusted selected command may set
`strict_dependency_readback`. No submission flag, extra RBAC, new admission
policy, collector change, or public verdict. A private capture or dependency
trial must also independently validate the recorded evidence before it can
qualify a check.

The selected command must be offline, in the current `qed-verify` namespace,
with the pinned verifier image, `gvisor-qed` RuntimeClass and `qed-verify`
priority class. The main Job and its Pod template carry an additional
worker-only label. Ordinary Jobs do not. The executor compares the API-created
Job against the submitted spec, including the controller-generated selector
and labels, then checks the exact named Job before and after a single complete
namespace Pod list. The selected Pod must be the sole relevant one, with the
exact controller's Job name and UID, distinct Pod UID, namespace and labels.
A replacement or disappearing previously observed Pod refuses the result.

The readback compares the whole serialized Pod spec with the submitted
intended template after a narrow normalization of known equivalent API
defaults. It checks the actual command, environment, working directory,
volumes, subpaths and read-only bits, security context, runtime, account and
network-relevant settings. It rejects new or changed fields. The namespace's
existing default-deny network semantics depend on the exact build/replay
label and current Cloud policies; this adapter does not read or prove the
whole cluster policy. The actual Pod's binding may add its node name and
region/zone topology labels. Default scheduler, DNS, service account,
termination message fields and priority/preemption must agree with the
current profile. Only the existing pool toleration and default 300-second
not-ready/unreachable tolerations are admitted, not the extra restrictions or
indefinite tolerations of warm DaemonSet Pods.

Read-only observation of the current warm Pods established the priority -1,
Never preemption, ClusterFirst DNS, default account/scheduler and the two
node topology labels. These are partial evidence of API defaults, not a
qualified main step. In particular the runtime's `status.image` is a config
digest; its `imageID` on those Pods uses the same pinned OCI digest without
the release tag in the submitted image. The exact main container's runtime
imageID must identify the pinned digest;
a different digest is unavailable until separately qualified. No inferred
manifest/config or platform equivalence.

Each successful object GET is bounded at 256 KiB and the unfiltered
namespace list at 2 MiB and 64 distinct objects. A list needs an explicit
items array, resource version, no continuation and no nonzero remaining
count. The three reads share a three-second bound within the caller's
existing wait deadline. API failure is a fault. The API client may process
its standard error response before returning a stream. The readback is not
a new namespace census or proof of object drain. No extra retry is added.

Only the same exact owned terminal Pod can supply the `step` container's
exit. It must have the same container identity in its termination state,
zero restarts and no other containers. The selected log request explicitly
names `step`; logs remain diagnostic, not an independent proof of complete
stdout. A mismatched or unavailable readback refuses the result and the Job
is cleaned up with the UID from the server receipt as a precondition. A
missing or invalid receipt cannot justify deleting a replacement by name;
TTL/reconciliation remain in place. Existing collector staging, path claims,
ordinary scheduling and NoRoom limits are unchanged.

The sealed step's `kubernetes_timing.attempts[*].pod_timing` includes an
optional `strict_dependency_readback` only on a validated terminal main
attempt. It binds SHA-256 of the submitted, admitted and final Job specs,
actual Pod spec and labels, distinct Job/Pod UIDs, and actual terminal
container status, plus exact pinned image and imageID and effective exit and
signal. The raw UIDs/spec values stay out of this evidence. The expected
field path must be present and consistent on selected successful counted
checks. It is absent on ordinary runs; existing seals keep their shape.
The digest evidence does not authenticate a policy change or establish
module coverage or reuse eligibility.

Benign generated fixtures exercise exact Job and Pod normalization, full
list selection, mismatched identity/configuration refusal, actual selected
KubeCluster readback with a loopback API service and UID-precondition
cleanup. The current Darwin build needs a temporary fail-closed compilation
stub for the pre-existing Linux-only local `pipe2` facility; no local
executor run is qualified by these tests. The executable and live gVisor
main-step path must be qualified on the pinned Linux release before enabling
any pilot.
