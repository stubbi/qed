# 0041: Spread the first Jobs of selected runs

Status: proposed, 8 Dec 2026.

## Context

On 7e0abf8 with Cloud cf8dd107, the three distinct prepared workloads
in the placement comparison all passed with no restart. The matched serial
wall time was 465.144 seconds (23.22 completed runs per hour). The three-run
cohort took 745.401 seconds (14.49 per hour). Execution slowed by factors
2.112, 3.736 and 3.822. Long Pod scheduling intervals were observed in all
three runs. The warm-placement overlap was unavailable. The numbers show
contention under concurrency; they do not establish node colocation.

The aggregate assignment observations on 84663aa are the next evidence step.
A full run-level node reservation still requires the durable writer fence,
immutable Job grants and reconciliation in proposed ADR 0040. A narrower
scheduler trial can test initial spread without depending on that lifecycle.

The 9 Dec 2026 elastic canary on 799bc92 provides direct worker-local
assignment evidence for eight native Lean v4.36.0-core runs. All eight
passed on their first attempt. The 64 main step attempts and 40 collector
Jobs each had a known terminal assignment. Of the eight first observed
collectors, all had an early assigned-node readback with other tracked
runs; five saw at least one other run on their node, one saw an exact
zero, and four had incomplete peer assignments. The maximum observed
lower bound was two other runs. Across all 104 Job operations, 94 had
other tracked runs at terminal observation, 65 saw a positive same-node
lower bound, 14 saw an exact zero with peers, and 40 had incomplete peer
assignments. The positive and incomplete counts can overlap. These are
readbacks, not intervals of simultaneous execution or a namespace census.

The 48 counted kernel attempts all requested 10 GiB. Their median memory
admission wait was 19.587 seconds (maximum 288.863), and maximum Pod
creation-to-scheduled time was 181 seconds. Across all 104 operations,
median scheduling time was zero seconds and median Pod start to container
start was seven seconds (maximum 121). The latter is not a measurement of
any single pull or mount operation. With elastic admission, the six
matched core cases had 10.1% higher throughput but 134.3% higher median
execution time than the earlier fixed-class cohort. One verifier node was
ready initially, a second after roughly six minutes, and a third later in
the wave. Different releases and node conditions prevent a causal
comparison. Observed co-placement supports testing the first-placement
hypothesis for native core sources as well as pairs. It does not identify
how much latency the rule can remove or prove the need for a reservation.

## Decision

Leave `QED_FIRST_PLACEMENT_SPREAD_CANARY` unset. This is a trusted
Kubernetes-only allowlist of at most three distinct exact tuples:
`environment-id:library-image-sha256:pair-input-sha256`, separated by commas.
Alternatively, allow at most three distinct native source tuples of the
form `source-core:v4.36.0-core:verifier-image-sha256:source-revision-sha256`,
separated by commas, all with one verifier image. Do not mix the source
and pair modes: they share the trial label, and a mixed cohort could
directly constrain the other class. Resolve the admitted environment and canonical pair fingerprint
or native revision digest before selecting a run. In source mode require
the exact immutable digest of the `ghcr.io/stubbi/qed-verify` image
(the bare pin or its canonical dated main-release tag and digest), the exact
v4.36.0-core toolchain and six-counted-export profile, with no library image, package
directory, packages or library paths. The native source revision validates
its own SHA-256 over the source, toolchain and optional citation. Both
ordinary source intake paths enqueue it as class S. This setting does
not select projects, other toolchains or other inputs within the core
profile. Prepare new synthetic revisions explicitly approved for public
fixture use, or use exact public source revisions with publication rights.
Do not put earlier private benchmark revision digests, candidate IDs,
proof hashes or other private research fingerprints in GitOps settings.
Reject duplicate or malformed settings. An unset value or `off` selects none. There is no
submission flag or global enablement. Dependency capture and guarded
private dependency trials remain excluded.
Shared replay, memory, wire codec, terminal polling, and other existing
selectors remain independent.

Every Job and Pod template of a selected run carries
`qed.so/placement-spread=trial`. Add one required Pod anti-affinity term
only to its first submitted Job with an unknown node. Match the trial
label and require an existing `qed.so/run` label different from the
run's own. Use `kubernetes.io/hostname` in the same namespace. The first
Job can be a staging collector. After that submission do not add the
rule again, even if the Job's node was not returned. Retain the ordinary
soft historical and warm preferences, live same-run placement constraint,
pool selector, tolerations, limits and existing affinity. Extend existing
requirements rather than replacing them. Later Jobs carry the trial label
but use the ordinary placement rules.

The scheduler evaluates new Pods against existing hard anti-affinity as
well as against their own terms. Restricting the selector to trial-labelled
runs avoids directly excluding unselected Pods. Warm holders do not match.
Other workload scheduling can still be affected indirectly by resource
use. The rule cannot reserve nodes during gaps between Jobs, establish
exclusive PVC placement, protect against an unselected run on the same
node, or fence a stale writer. This is a placement trial, separate from
the proposed durable reservation.

Kubernetes documents the
[hostname topology, namespace scope and required anti-affinity rules](https://kubernetes.io/docs/concepts/scheduling-eviction/assign-pod-node/).
The [v1.36 scheduler](https://github.com/kubernetes/kubernetes/blob/v1.36.0/pkg/scheduler/framework/plugins/interpodaffinity/filtering.go)
checks both incoming and existing anti-affinity. The
[cluster autoscaler FAQ](https://github.com/kubernetes/autoscaler/blob/master/cluster-autoscaler/FAQ.md)
describes simulation of unschedulable Pods. Qualify the actual Cloud
v1.36 autoscaler, hostname labels and CSI placement; these upstream
interfaces are not proof of scale-up in our pool.

Only a Pending first Pod with the exact submitted and API-returned
generated anti-affinity rule, matching run and trial labels, and the
exact owning Job name and UID can establish a trial-related room refusal.
After the ordinary startup margin, recognize the scheduler's
`didn't match pod anti-affinity rules` condition when it reports
`PodScheduled=False` and `Unschedulable`. Use the existing typed `NoRoom`
path and its bounds. A missing identity, different rule, arbitrary
unschedulable message, admission error or existing-pods-only rule does
not establish this refusal. Later Jobs retain ordinary classification.
Keep the existing absolute retry deadline check before submission;
an expired unsubmitted attempt does not spend the first-placement trial.

No node access, additional API read, resource, quota, mount, isolation,
permission or proof condition changes. The approved pool minimum and
maximum remain one and four. Do not raise the minimum or add anchor Pods.

## Qualification

First record same-release isolated and three distinct concurrent workloads
under the existing flags, with the aggregate assignment observations
and complete sealed outcomes. After independent review, test the exact
allowlist under the same pinned images, limits and inputs. Check that the
generated Pod rule is admitted and that pending first Jobs can trigger the
existing autoscaler. Observe both warm placements and natural scale-up;
do not flush caches or force node replacement.

Compare throughput, per-key execution inflation, queue and Pod scheduling
intervals, aggregate assignment overlap, and any volume moves or faults.
Require identical required checks, hashes and evidence coverage.
Use ADR 0040's sustained goal of at least 1.8 times the matched serial
throughput (at most 258 seconds for the current three-run wall baseline)
and each key's maximum and 95th percentile at most 1.5 times its isolated
median over repeated cohorts. Small cohorts cannot establish a percentile.
Keep failed attempts and unavailable observations in the record. Test
unselected traffic separately. Remove the setting if latency, fairness
or room behavior regresses. This canary does not qualify a global
placement rule or the durable reservation.

For the source extension, the 799bc92 observations above justify a
bounded trial, not activation or a throughput claim. Obtain explicit
approval for the number of new jobs first. Before switching modes, leave
the selector unset and confirm no earlier trial-labelled Jobs or Pods
remain. Do not use a process restart as evidence that they drained.
On the new reviewed worker release, keep the verifier digest, class
reservations, run and step
limits, staging codec and existing pool limits fixed. Compare identical
native revision inputs under ordinary and opt-in settings, including
isolated runs and three distinct concurrent source workloads. Include
unselected traffic and ordinary class behavior in the qualification;
report the effects of existing and newly ready nodes. Compare observed
assignment lower bounds with their unknown coverage, memory admission,
Pod scheduling and startup, natural autoscaler target-to-ready timings,
accepted-to-terminal time and throughput. Keep failed or retried jobs and
require first-attempt verdicts, counted kernels, axiom checks and signed
evidence to remain complete. The 1.8-times matched serial throughput and
1.5-times isolated execution bounds above are goals for repeated samples,
not results of the eight-job observation. Hold on any unselected or
isolated regression, unexplained affinity faults or incomplete evidence;
remove the selector rather than raising quotas or weakening a check.
If first spread does not sustain lower overlap through subsequent steps,
return to ADR 0040's exact readback and durable lifecycle work. Do not
interpret this trial as a durable reservation.
