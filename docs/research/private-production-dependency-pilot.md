# Exact private dependency pilot

The first production trial uses a private ordinary pair in the core
Lean 4.33.1 environment. It is separate from the public package registry.
No package name, repository, user-supplied path or client flag decides
whether any compiled dependency can be taken as given.

An operator configures an exact private owner anchor, environment,
immutable verifier reference and pair fingerprint. The worker first
checks the current owner, batch, grant, job, lease, input generation and
run. Only the selected base runs the additional capture. Every normal
build and check still runs. In particular, both counted kernels replay
the entire fresh synthetic root; the five configured export readers and
the existing comparator policy remain in the record.

The two pinned observers report the actual finalizers, ordered import
edges, loaded olean and IR files, data choices, ordinary declaration
inventories, and exact selected ordinary kernel constants. Their
separate schemas describe the different Lean and Lean4Lean per-module
finalizers. The pilot refuses overlapping ordinary declarations, missing
or different toolchain closure, split ordinary run output, unbound file
identity and incomplete or conditional base declarations. QED's trusted
worker independently hashes every observed file in the immutable copies
and binds every ordinary base declaration to the parsed challenge export.

The base report names the source, exact compiled parts, root digest,
tool identities, required actual checks and their recorded steps. Its
canonical digest and bundle digest are in the sealed attestation. The
base's recording intent is fenced to its same private owner and batch.
Its v1 module records are byte transport only; they provide no coverage
authority. The private registry and API use the same exact module
lookup and compiled bytes.

The trial selector independently pins the earlier base verification
and attestation, one exact module locator, bundle and report digests and
the published Ed25519 key. The worker verifies the signed covering log
suffix and complete report against the current descriptor, then checks
every exact part and materializes it in a unique run-local sealed
directory. Each selected step receives only the exact read-only
dependency root, without a writable ancestor or alias. Nothing changes
the global environment descriptor or another owner's records.

The fresh challenge and solution are built again. Before any reduced
counted replay, both ordinary modules' actual views must match the
earlier full coverage under each respective finalizer. No shared import
state, cached proof, unqualified toolchain subset or earlier solution
coverage is assumed. A trial's standalone challenge remains a freshly
checked module, even when its solution imports it. The ordinary exports,
module checks, axiom analysis, comparison and all configured kernels
run. Only the exact counted replay input switches from the fresh root
to two separately replayed new modules. A full comparison trial carries
the same materialized dependencies and observations. A failure after
dispatch never changes its mode.

The private trial's independently selected recording intent requires the
exact actual report marker. A marked trial cannot publish a theorem or
retain reusable v1 modules. A pre-dispatch admission refusal leaves the
established ordinary verification path; record no dependency claim.

Both selectors are off unless configured. The initial two-entry trial
allowlist has one shared owner, base, image and report, with distinct
exact inputs. Run one revision in full mode and the other in incremental
mode, then swap. Measure actual API receipt, queue, staging, sandbox
execution, recording and signed-head readiness separately. Compare the
same new source and exact dependency identities, not a cached verdict.
The signer currently scans the complete log on each signing iteration.
A temporary, reviewed shorter head interval is reasonable for the
small measured pilot log; do not silently treat that as a scalable
long-term signing design.

The target is substantially lower single-proof latency and parallel
throughput without reducing the verification guarantee. A fresh root's
earlier hosted compute time is not production receipt-to-seal time.
The selected production trial must establish its own measurements
before any expansion.

## Hosted measurements behind the pilot

Two hosted runsc experiments on an ordinary Init → A → B → fresh C fixture, with no Mathlib,
motivate the pilot. Neither is a production latency or a verdict. Their pull requests are
research only and may be closed, so the numbers are kept here.

- #205 at `569bd057`
  ([run 48080421949](https://github.com/stubbi/qed/actions/runs/48080421949), 8 Dec 2026) ran
  the two counted kernels alone, each command in its own sandbox. Replaying only the fresh
  module C over the checked A and B took 0.41 to 0.43 s per kernel. A full replay of C's root,
  its imports included, took 44.9 and 45.1 s with Lean's kernel and 67.5 and 67.2 s with
  lean4lean, for two fresh revisions of C. Every step exited 0.
- #210 at `4ed11ecc`
  ([run 48091249204](https://github.com/stubbi/qed/actions/runs/48091249204), 8 Dec 2026) ran
  QED's complete project and source pipelines over a checked base. The base A → B passed the
  full policy in 121.5 s by the harness's clock (121.2 s from its first to its last step line in
  the run's log). For two fresh revisions of C, run in reversed order, the complete pipeline
  took 120.9 and 119.4 s with full replay, against 4.96 and 4.89 s with module replay: 24.4
  times faster. The run's log has all 69 step lines and their times. All 69 steps and all 35
  kernel outcomes across the 5 runs passed, with no nonstandard axioms. The time runs from
  pipeline entry to the local seal and includes the fresh runsc sandboxes. It excludes
  dependency preparation and admission, the API, the queue, Kubernetes volumes and the
  published signature.
