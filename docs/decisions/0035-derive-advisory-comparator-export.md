# 0035: Derive the advisory comparator's export in its Job

Status: proposed, 8 Dec 2026. Amended by ADR 0047: the trial follows the shared replay
selector, which names one exact pair or every pair of one library image.

## Context

In the warm exact-pair production trial with shared module replay, a 5 GiB counted replay trial
and raw staging, the run passed in 187.85 seconds. Both counting module kernels ran in about
12 seconds each, without a memory reservation wait. The comparator's stage-in took 41.44 seconds
and transferred 83,252,837 bytes. It copied the renamed solution export. This is a measurement
of one run, not a general estimate of comparator speed. ADR 0034 addresses transfer encoding.

The solution and its renamed copy differ only by the comparator's existing deterministic name
rewrite. The worker already has the original export. The same original is staged on the run's
volume. Copying a second, nearly identical file consumes the copy Job, shared volume and transfer
budget. The comparator is advisory for this environment.

## Decision

Leave the prototype disabled. A trusted operator may set `QED_COMPARATOR_DERIVE_CANARY` to the
exact qualified immutable verifier image reference. It applies only with the Kubernetes executor
and the exact `QED_SHARED_MODULE_REPLAY=canary:...` selection of ADR 0026, with a `Statement`
pair and an advisory comparator. The current `QED_VERIFY_IMAGE` and the environment's recorded
verifier reference must match the qualification reference. A later image pin that differs uses the
established path. No submitted spec can opt in. Counted comparisons, same-name pairs, other
pairs and projects use the existing commands and staging.

For inputs of at most 256 MiB, the worker reads the solution bytes against the exact identity
from its parsed export (`sha256` and size), computes the same existing deterministic rename,
and records its expected hash and size. The worker does not write the duplicate to the staged
paths. A result over 256 MiB also uses the existing path. The original export, challenge export
and comparator configuration retain their existing read-only mounts.

The pinned verifier's internal `comparator-derive` command reads the original bytes once,
bounded by the expected size, and checks their hash and size before deriving. It requires the
same expected hash and size of the renamed bytes, creates a new file in the existing disposable
comparator scratch directory (1 GiB), writes it, and verifies the written file's identity. It then
replaces itself with the same `lake comparator` command, with the solution path in that scratch.
The attestation records the full wrapper and comparator command and both identities, including
the expected renamed identity under the existing `solution_export_sha256` field.

Preparation or exec failure exits with a non-verdict code (70). It is a comparator fault, never
an acceptance or rejection. A worker-side derivation error also records a comparator fault.
The wrapper does not retry an identity mismatch through the legacy path. A successful exec
preserves the comparator's status. The existing advisory/counting distinction remains unchanged.
Preparation and comparison run in turn under the same memory reservation, timeout, and sandbox.
The trusted OOM retry still uses a fresh Job. Nothing new is written back from the scratch. No
mount, credential, network opening, resource limit, or trust rule is added.

## Qualification

Compare the same sealed ordinary pair and exact pinned verifier and library images, first with
the established path, then the derivative trial. Exercise the existing `lake comparator` under
gVisor with the actual CPU, memory, scratch, and deadline limits. Check the exact original and
renamed hashes and sizes, comparator arguments and status, and unchanged counting results.
Record the collector and comparator timings, transferred bytes, peak memory and full end-to-end
latency in repeated warm and cold runs, including concurrent runs. This change moves work into
the comparator Job; it has no measured saving until those trials pass. Hold if the comparison
faults or the latency or resource measurements regress. Remove the setting to return to the
established path. Requalify each new verifier image before selecting it.
