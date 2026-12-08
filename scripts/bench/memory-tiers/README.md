# Counted kernel memory tiers

This hosted ordinary replay experiment uses the exact signed current verifier and repacked
library of the linked-project qualification. It pulls and extracts them once. It checks the
signed core profile names the two counted module kernels, then compiles the pair profile's
same two ordinary `import Mathlib` modules at 10 GiB in runsc. It produces a module for each
and runs the normal module check before measuring replay. The build and check must succeed.

The compiled modules are held read-only and their bytes are hashed before replay and after
every attempt. Each counted kernel runs a fresh process for each of the same two modules,
in the same order, using the pair profiler's verbose command. Every attempt uses its own
runsc container. The fixed memory sequence is 5, 10, 8, 5, 10 GiB, with both kernels in order
(Lean, then lean4lean) in every round. Every attempt runs with 2 CPU, no swap, no network,
read-only root and library, uid and gid 65534, dropped capabilities and the same pinned
finite host and guest FD limits as the pair profile.

The first replay is **after the library pull, extraction, both builds and module check**.
It is not a physically cold filesystem. The second kernel has already had an earlier
kernel attempt, even in the first round. Each row records its sequence and number of prior
kernel attempts. Later attempts may reuse cached pages, including pages charged to another
cgroup. No host cache is flushed. Compare the early 5 GiB attempt to the repeated 5 GiB
attempts and surrounding 10 GiB baselines; compare the two kernels separately.

The artifact records the exact signed image identities, source and module SHA-256 values,
every attempted command and limit, actual enforcing cgroup memory limit and peak, CPU
accounting, guest FD limits, process wall time and RSS, log SHA-256 values and disposition.
A pass needs the command to succeed under the verified enforcing limits, with complete
final peak, no OOM event and unchanged module bytes. OOM kill and OOM event are distinct
observations. Exit 137 alone is not proof of OOM. A nonzero command exit with matching timer,
FD and peak evidence is a failure; an incomplete or unmeasured attempt has no verdict.
An OOM kill may end the container before a final sample; its raw OOM evidence remains
visible but the missing exact peak cannot be inferred. All ten planned replay attempts are
made even if a lower tier fails. A missing or no-verdict attempt or a failed 10 GiB baseline
makes the workflow fail, while observed lower-tier faults remain experimental results, not
qualifications. The per-tier pass fields are evaluated independently.

This is a disposable hosted Docker experiment, not a production pod with a containerd
image volume, PVC, Kubernetes scheduling or competing pods. It cannot establish a safe
production limit or permit fewer checks. A lower limit requires real runtime qualification,
including a cold node, normal concurrent workload and an explicit fallback. No proof verdict
or resource setting changes in this harness.
