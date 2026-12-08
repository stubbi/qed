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

## Decision

Leave `QED_FIRST_PLACEMENT_SPREAD_CANARY` unset. This is a trusted
Kubernetes-only allowlist of at most three distinct exact tuples:
`environment-id:library-image-sha256:pair-input-sha256`, separated by commas.
Resolve the admitted environment and canonical pair fingerprint before
selecting a run. Reject duplicate or malformed settings. An unset value
or `off` selects none. There is no submission flag or global enablement.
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
