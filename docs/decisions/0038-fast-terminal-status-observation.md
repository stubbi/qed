# 0038: Observe terminal Pod status sooner

Status: proposed, 8 Dec 2026. Amended by ADR 0047: the trial follows the shared replay
selector, which names one exact pair or every pair of one library image.

## Context

The collector measurements of ADR 0037 show terminal-status polling intervals of
about 2,005 ms, even when a tiny collector's runtime-reported container duration
is zero or one second. The worker observes the Pod once immediately after the
log stream ends. When it has not ended, the next read waits two seconds. A pair
has several serial Jobs, including collectors. These waits add to the critical
path even when the transfer itself is small.

## Decision

Leave `QED_FAST_TERMINAL_POLL_CANARY` unset. The operator may set it to `on`
only with the Kubernetes executor and the exact shared-replay pair selector
(ADR 0026). The selected run fixes the policy before its first Job and retains
it for every collector, main step and memory retry. Other runs retain the
existing interval. The candidate and sandbox do not select it.

After a clean log EOF, keep the first Pod read unchanged. If its status is
not terminal, sleep 250 ms, then read the same Pod again. Limit the accelerated
sleeps to eight, and only to the first two seconds of terminal status
observation. The last accelerated sleep may be shorter to end that window.
A slow API call reduces the number of accelerated reads. After the window or
eight accelerated sleeps, wait the existing two seconds between reads.
This adds at most eight rapid GETs per submitted Job. There are no new lists,
watches or permissions.

Keep the initial Pending observation, log streaming, failed log stream path,
deadline checks, terminal status interpretation, quota errors, resource limits
and cleanup unchanged. No status from the log or candidate supplies a verdict.
A faster observation may detect a terminal result or expired deadline sooner,
without changing the deadline or the status on which the decision rests.

## Qualification

Use the same sealed pair, verifier and environment pins, resources and other
canary settings, first with the flag unset and then enabled. Compare ordered
main and collector `terminal_status_poll_elapsed_ms` observations, terminal
results, completed archive bytes, export hashes, step count and full run latency.
The new cadence is a worker-only change; the verifier image and evidence schema
stay unchanged. Test a default run alongside an enabled run and compare
concurrent API request volume and refusals before any wider use. Remove the
setting to restore the normal cadence.
