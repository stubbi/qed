# Counted replay with a checked generic dependency closure

This is an ordinary fixture experiment for ADR 0028's proposed exact dependency
identity and ADR 0031's read-only delivery. It uses no Mathlib or other package
download. The toolchain supplies `Init`. Module A defines the identity function
and proves its result, module B imports A and uses that lemma twice, and module
C imports B and proves a new declaration using A and B. These are two separate
stable dependency roots, not a test of general Lake package resolution.

The experiment runs the actual signed QED v4.33.1 compiler, exporter, module
checker and both counted kernel binaries. It builds A and B once in separate
containers. The host seals every emitted `.olean` part, and records the exact
source bytes, ordered dependency edge to A's selected manifest, compiler command
and import roots. The toolchain identity binds the signed verifier digest,
actual compiler and checker binary hashes, core profile and reference table
hashes and Lean Git hash. The image digest binds the remaining toolchain files.
The records are fixture identities, not the proposed production package schema.

Before any fresh C is attempted, the actual module checker produces `QedRoot`
for A and B, the exporter produces their reachable declarations, and both
counted kernels run `--fresh QedRoot`, independently checking their full
closure including Init. A failure stops the experiment. These results are not
a public registry admission or a QED attestation. This research harness does
not execute the trusted worker's reference/axiom analysis or advisory kernels.

For each repetition:

- Compile fresh C source, with a new declaration name, against separate
  read-only A and B roots. Also compile a matched import-only C in its own
  directory and sandbox. The control never supplies a proof input.
- Run the actual exporter and module checker on C. The latter makes a new
  synthetic import root for C.
- Run each counted kernel on that root with `--fresh`, then on C with ordinary
  module replay (the latter checks C's own declarations using the checked
  imports). Both commands receive the same sealed C and immutable A/B parts.
  The second repetition reverses that order. The host rechecks the exact
  inventory and hashes before and after replay.

The first repetition runs the import-only control before the fresh build; the
second reverses that order. Each command runs in its own Docker runsc container
with uid 65534, no network, read-only root and dependency mounts, dropped
capabilities, 2 CPUs, 10 GiB RAM, no swap, finite verified FD limits and the
host's enforcing cgroup peak measured by the existing pair step profiler.
No candidate process stays alive or shares mutable state across runs.

The GitHub-hosted pull request workflow uses exact signed verifier
`ghcr.io/stubbi/qed-verify@sha256:a0e8853863e28e16fc32d9ba3212a56eff216278df47468ff226f5b4b8227b4b`,
signer commit `7a8b18d48dcd9050ef6ed9d91358210415bf4041`. For an independent
disposable Linux amd64 run, install the same pinned complete runsc runtime and
Cosign as the [pair step profiler](../step-profile/README.md), then run:

```sh
python3 scripts/bench/dependency-profile/profile.py \
  --verify ghcr.io/stubbi/qed-verify@sha256:a0e8853863e28e16fc32d9ba3212a56eff216278df47468ff226f5b4b8227b4b \
  --verify-commit 7a8b18d48dcd9050ef6ed9d91358210415bf4041 \
  --runs 2 --timeout 900 --out "$RUNNER_TEMP/dependency-replay"
```

Keep the artifact. The base manifest and separate base check identify what was
built and independently checked. Per-C manifests identify new source and
compiled parts. Every attempted command has its own result, timing, output
and failure evidence in `steps.jsonl`. Compare successful full/module pairs
with identical C and base manifest hashes. Do not sum independent kernel
measurements and claim a production critical path.

The measured difference is dependency replay work avoided, including changed
import and replay behavior. The import-only build is a matched proxy, not
internal Lean phase timing. Host caches are not flushed. Module replay still
imports compiled dependencies in a fresh process. This does not demonstrate
an in-memory preloaded environment, cross-tenant state reuse, a complete QED
verification, or a 10× representative fresh-proof improvement. It is a first
check of the dependency-only reuse prerequisite.
