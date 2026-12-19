# 0036: Prefer observed warm nodes for an exact pair

Status: proposed, 8 Dec 2026. Amended by ADR 0047: the trial follows the shared replay
selector, which names one exact pair or every pair of one library image.

## Context

On the first production 5 GiB exact-pair qualification, both initial Pods were
scheduled immediately and waited 167 seconds from Pod start to container start.
A repeat took one second for initial preparation. Another concurrency sample
had a 300-second build API interval against 17 seconds in its comparison run.
These observations motivate a placement trial. They do not establish which
part of the image, mount or runtime startup caused the difference, or whether
the concurrency sample was due to node contention.

The cloud already uses separate verifier and library warming DaemonSets on its
Lean nodes. A ready Pod for the exact admitted images provides evidence that the
images and mount started on that node. It does not measure resident pages,
available memory or disk, or spare CPU. The run's volume still takes time to
attach.

## Decision

Leave `QED_WARM_PLACEMENT_CANARY` unset. The operator may set it to `on` for the
Kubernetes executor only with the existing exact shared-replay canary policy
(ADR 0026). It uses the same environment ID, admitted library image digest and
sealed pair input fingerprint. There is no submission setting, global enable
or change to the other canaries.

Before the first free Job placement of the selected run, if there is no
historical node, make one read-only namespace Pod list request with a
128-object page limit and a one-second timeout. An unavailable, truncated or
timed-out list leaves current scheduling unchanged. Match Ready, running,
non-terminating Pods of both warming DaemonSets, including their controller
owner, pool, runtime class, exact verifier image and selected read-only library
image mount. These checks serve scheduling only; they grant no trust to a
library or an export.

Count distinct other active run IDs by node using nonterminal run Pods and the
worker's active runs' last assigned nodes, including between Jobs. Read the
latter without waiting for their volume locks. If assignments are missing or
unreadable, the overlap observation is incomplete. With a complete observation,
prefer warm nodes without any observed other active run; if there are none,
prefer all observed warm nodes. With an incomplete assignment observation,
prefer only on warmth. With no warm candidate, do not add a preference.

The preference is soft node affinity, with one equal-weight singleton node-name
term per candidate. Keep the existing node selectors,
required affinity for live steps and historical volume placement preference.
Do not reserve a node, delay a run until a warm node appears, query nodes, or
change autoscaler policy, budgets, mounts, isolation, scheduling limits or
proof checks. The scheduler may place a Job elsewhere. There are no new
permissions or resources.

Seal the optional first-placement observation on its step attempt. The first
Job can be a staging collector. Include only nullable warm candidate count,
warm candidates without another observed active run, whether the assigned
node was among the observed warm candidates, and distinct other active runs
on it at the time of observation. Both overlap counts (warm candidates without
an observed other run and other active runs on the selected node) are
unavailable if assignment observation is incomplete; selection is unavailable without
a reported node. Node names, run IDs and Pod objects remain internal. Counts
refer to the observation, not guaranteed idle capacity or actual concurrent
execution.

## Qualification

Land the default-off code and tests before changing trusted cloud configuration.
Compare the same sealed pair, pinned images, initial memory tier, wire codec
and resource limits, with and without the hint. Repeat on cold and already
warm nodes, and under concurrent run load. Record the observed warm candidates,
selected warmth, overlap, stage-in, actual Pod and container intervals, complete
wall time and the required kernel verdicts. Report unavailable observations
without substituting zero. Hold separate queue, fairness and resource evidence;
a faster repeat alone cannot establish scale.

Enable the canary only after independent review and a same-release unhinted
production baseline. Remove the flag to recover existing scheduling. Even an
improvement on this pair cannot qualify a default or an additional capacity
purchase. No production change is part of this proposal.
