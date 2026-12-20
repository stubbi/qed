# Engine status

2 Dec 2026, branch `engine`. What is built, what was measured, and what remains. The design is in
[verification.md](verification.md).

## Built

| Area | Where | State |
| --- | --- | --- |
| Export reader and hashes (type, closure, statement, local; Tarjan SCCs; bounded parser) | `crates/qed-learn/src/export.rs` | built, unit tested |
| Core check against the toolchain's `Init`, pair check, same-name check, listing with status | `crates/qed-verify/src/analysis.rs` | built, tested by the attack corpus |
| Pipelines for pairs and projects as ordered steps, live logs, measuring shim, sealed outputs | `crates/qed-verify/src/pipeline.rs`, `local.rs` | built, run end to end |
| Per-toolchain kernel profiles; restricted exports for kernels that decline non-standard axioms | `crates/qed-verify/src/env.rs` | built, measured |
| `qed-export` for v4.33.1 and v4.36.0 | `deploy/lean/` | built and used |
| Attestation v3, canonical JSON, hash-chained log, Ed25519 heads, Rekor client and fake | `crates/qed-core/src/{attestation,canonical,log,rekor}.rs` | built, unit tested; Rekor never called |
| Blob store (local, S3) with log capture and truncation | `crates/qed-core/src/blob.rs` | built; S3 adapter not run against a bucket |
| Witness protocol: keys, signed runs, verification, agreement | `crates/qed-core/src/witness.rs`, `db/witness.rs`, `qed-verify witness` | built, run once locally |
| Migration `0002_engine.sql`; queue, registry, runs, recording, log check, lookup by hash | `migrations/`, `crates/qed-core/src/db/` | built, tested against Postgres 16 |
| Worker: job loops per cost class, leases, backoff, fault retries, head signing, sweeps, metrics | `crates/qed-worker/src/` | built, run locally |
| Kubernetes executor (one Job per step on the run's volume, files moved by `collect` Jobs over pre-signed URLs) | `crates/qed-worker/src/kube/`, `crates/qed-verify/src/{transfer,collect}.rs` | built; specs unit tested; the good pair passes through a fake cluster in bubblewrap on both toolchains; pods pass stubbi/cloud's admission policy; never run on a cluster |
| Ingest: declared repositories (`QED_PROJECTS`), `submit-project`, comparator configs | `crates/qed-worker/src/ingest/`, `crates/qed-worker/src/declared.rs` | built, tested against Postgres. The source importers were removed on 13 Dec 2026; outside sources submit through the verification-batch API (ADR 0017, ADR 0043) |
| PISA client behind a port, off by default, never a verdict source | `crates/qed-worker/src/pisa.rs` | built with a fake; not deployed |
| Images | `deploy/worker`, `deploy/verify` | written with pinned digests; not built (no container runtime here) |

## Measured

**Kernel profiles.** v4.36.0: six kernels and `lake comparator`, all counted. v4.33.1: the
toolchain's `leanchecker` and lean4lean built at `8a3735a` (`61ff34d` before 19 Dec 2026), by module
replay, counted; the v4.36 kernels and comparator advisory. On the full v4.33.1 `Init` export
(57,972 declarations), the v4.36 `leanchecker`, `leanchecker-paranoid`, `con-leche` and `con-ron`
accept; `lean4lean --import` rejects (`Decidable.intro` unknown) and `nanoda` panics. Details in
verification.md.

**con-leche and con-ron decline non-standard axioms.** On a project with its own axiom they exit 2
("not implemented yet: non-standard axiom"); with `sorryAx` they exit 2 ("declined … skipped for
tolerated axioms"). They now check the export without the declarations that rest on other axioms,
and each step records how many it left out. nanoda is given the project's declared axioms as
permitted; otherwise it panics on any declaration that uses one.

**Export determinism.** Byte-identical exports across repeated runs for the same input and order
(a small file, a pair, the full v4.36 `Init`). Binder info is left out of hashes (see verification.md).

**A Mathlib pair** (catalogue entry `oeis-a373561`, environment `v4.33.1-mathlib-0df444a3`, 2 CPUs,
8 GB, other jobs running): build of the statement 11 s, its export 5 s, build of the proof 66 s
(4.4 GB peak), its export 65 s, analysis 0.1 s, `leanchecker` 103 s (3.7 GB), lean4lean 94 s
(4.2 GB), the five advisory v4.36 kernels 2 to 9 s each on the exported closure. With a warm page
cache the first pair measured took 2 minutes in total. Two Mathlib pairs at once on 8 GB were killed
by the out-of-memory killer, so local runs take one Mathlib job at a time.

**The demo project** (`/home/claude/qed-tools/projects/demo`, 8 declarations, v4.36.0, six counted
kernels): pass in 16 s; fetch 0.05 s, build 2.6 s, export 1.4 s, kernels 0.3 to 5 s each; con-leche and
con-ron checked it without 4 declarations (the project's axiom, the theorem that uses it, the theorem
with `sorry`, and `sorryAx`). Listed: 5 verified, 1 conditional (`Demo.uses_axiom`), 1 incomplete
(`Demo.todo`). A second commit was ingested and verified as a new candidate.

**A witness** ran the same project with its own key: result pass, verdict `agree`, 34 hashes compared,
every step in agreement. A copy with an edited attestation was refused (signature does not verify),
and a second submission of the same run was refused as a duplicate.

**The log.** `qed-worker verify-log`: every link, every stored attestation and the latest signed head
check (22 entries at the time of writing). An attestation edited in the database is found (test).
Heads were anchored in the in-memory Rekor fake, with inclusion proofs checked.

**Catalogue end to end.** 30 pairs were ingested from the statement catalogue into `catalogue-a`
(by the catalogue importer, removed on 13 Dec 2026 by ADR 0043); the worker drains them one at a
time. At the time of writing: see the query below, as the drain is
still running.

```
psql -h 127.0.0.1 -p 5433 -U qed -d qed -c "select result, count(*) from verifications v join candidates c on c.id = v.candidate_id where c.source_id = 'catalogue-a' group by 1"
```

## Tests

| Suite | Count | Needs |
| --- | --- | --- |
| `qed-core` (canonical JSON, attestation, log, Rekor proofs, blobs, witness, queue, recording, log check) | 27 | `DATABASE_URL` for the database tests |
| `qed-verify` unit (export, hashes, analysis, sandbox, shim) | 17 | bubblewrap for the sandbox test |
| `qed-verify` attacks | 49 | `QED_TEST_ENV` (a toolchain) |
| `qed-worker` (ingest, layout, pod specs, config) | 18 | |

**Attacks.** All 49 pass on v4.33.1 (`env-test-v4.33.1-core.json`): every attack ends non-pass
with the reason its test names; the good proof, the disproof and the hostile statement with a good
proof pass. 26 prototype attacks, 7 proofs of concept and 3 scratch files of the first review, 9 new
attacks (n01 to n09), and 4 plain fixtures. The corpus was not run on the v4.36 profile.

## Since the first report

- **Listing.** Each declaration is judged on its own (`crates/qed-learn/src/listing.rs`, migration
  0003): verified, conditional (declining kernels recorded as declined), incomplete (sorryAx, never
  listed), unchecked. `declarations.kernels` says which counting kernels accepted or declined it.
  Environment files name each kernel's family and the toolchain's own checker.
- **Dependencies.** `fetch:dependencies` fetches manifest packages in the sandbox with network, or
  links the environment's package at the same revision. Measured here: a project that pins
  `plausible` at `b7eb330` on v4.33.1 passes; the fetch (a GitHub clone through the proxy) took 1 s,
  the build of plausible and the project 22 s (758 MB peak), the two counting kernels 1.4 s each.
- **Environment sharing, measured with the v4.33.1 Mathlib environment.** A project that pins
  Mathlib `0df444a3` linked all nine packages from `/home/claude/qed-env` in 12.7 s. Its build then
  stopped because Lake tried to write a missing `.olean.hash` file into the read-only environment.
  This environment was assembled from Mathlib's cache and lacks some trace files. A second attempt
  mirrored the packages as trees of links. Lake judged their URLs changed, cloned all nine again
  from GitHub (179 s, about 1.3 GB), and compiled the 594 modules the project imports from source
  in 722 s (879 s CPU, 1.5 GB peak). That path was dropped: it downloads what the environment
  already has, and the links alone cost 500 MB of blocks for Mathlib. Environment images must be
  complete (`lake build --no-build` succeeds), and a build that writes into the environment now
  faults instead of failing.
- **Environment replay.** `qed-verify env-replay` and `qed-worker record-env-replay`. On the
  `Mathlib.Logic` slice (57 modules): v4.33.1 `leanchecker` passed in 38 s (52 s CPU, 2.6 GB peak);
  lean4lean was killed by the out-of-memory killer at 5.5 GB on this 8 GB machine.
- **Batches and statements.** Declarations are written 5,000 rows per statement with `unnest`; each
  distinct statement is stored once in `statements`.
- **Comparator.** It rejected every pair with `Const not found in challenge 'semiOutParam'`:
  v4.36.0's comparator seeds its comparison with `semiOutParam`, which QED's list of primitives
  lacked. Past that, it could not write the temporary file it gives each kernel, because the
  sandbox's `/tmp` belongs to root. Both are fixed, and the good pair passes the comparator on
  v4.36.0, where it counts, and on v4.33.1, where it is advisory. A missing constant in the
  challenge's export is now a fault, never a rejection.
- **unwrap/expect.** None left outside tests, except the metric definitions, which are forced at
  start-up.

## Remaining

1. **Mathlib, Physlib, CSLib and Reservoir end to end.** Not run here: Mathlib's build is 6.5 GB
   (8,322 modules at `0df444a3`) and this workspace has about 2 GB free. The plan for the qed-lean
   node is below.
2. **Gating on the replay.** Done for library images by ADR 0048, and removed by ADR 0058: the
   replay of `v4.33.1-fc-9097e2f9` sealed its set in production on 19 Dec 2026, and QED now takes
   that image as given instead, so its runs count their kernels without a set. QED no longer
   replays library images. The `relist` of ADR 0052 for a library image, and the one-time scan of
   its pinned sources for anything that turns the kernel check off, come in later changes.
3. **sqlx compile-time checks.** Not done: it needs `sqlx-cli` and a committed `.sqlx/` directory,
   and every query rewritten as a macro. Queries are checked by the database tests instead.
4. **Not wired:** the Kubernetes manifests in `stubbi/cloud`, the public log mirror, a QED-operated
   second witness (supported by `--qed-operated`, not run), Rekor against the public instance.

## Measurement plan for the qed-lean node (cpx52: 16 vCPU, 32 GB)

Each item records wall time, CPU time, peak memory and disk, from the step records.

1. **Environment image for Mathlib at one release tag** (the latest `v4.X.0`): `lake build` from
   source, never from Mathlib's cache (ADR 0005), then `lake build --no-build` must succeed. Record
   the build time, the CPU time and the size (6.5 GB at `0df444a3`).
2. **Environment replay**, one root at a time to bound memory: `env-replay --root Mathlib.Logic`,
   then the larger subtrees (`Mathlib.Algebra`, `Mathlib.Analysis`, …) and finally `--root Mathlib`.
   Here `leanchecker` used 0.9 s CPU per module on `Mathlib.Logic` and peaked at 2.6 GB. Linear
   scaling would give about 2 CPU hours for Mathlib, but deeper modules import far more, so expect
   several times that. lean4lean needed more than 5.5 GB on 57 modules. If one root does not fit in
   32 GB, the replay runs per subtree with fewer Lean threads (`LEAN_NUM_THREADS`).
3. **Mathlib as a project** at the tag: `export:project` of every Mathlib module (expected tens of
   GB of NDJSON; the export is streamed to disk and must fit in the pod's `ephemeral-storage`), then
   each export kernel. If one export does not fit, export and check per subtree; the listing then
   names the subtree each declaration was checked in.
4. **Physlib and CSLib** at their release tags, each in an environment that has their pinned Mathlib
   (or the shared one when the revisions match). **One Reservoir package** with a Batteries
   dependency.
5. If any of these does not fit the node, the answer is a dedicated node with 64 GB and 300 GB of
   local disk for XL jobs (cost class XL, parked until such a worker exists).

## Standards not met yet

- `cargo deny check`: not run; `cargo-deny` is not installed here and there is no `deny.toml`.
- Observability is partial: JSON logs and Prometheus metrics exist; no OpenTelemetry traces.
- Property tests: canonical JSON and the export parser have unit tests, no property tests yet.
- Images: not built, so no SBOM or signature exists yet.
- sqlx queries are checked at run time by the database tests, not at compile time.

## Open decisions

- Settled: ADR 0003 records why every verdict comes from `qed-verify`; AGENTS.md's Checking row and
  `docs/architecture.md` say the same since #1.
- Whether a project with `sorry` or its own axioms should be listed when two of six kernels check it
  only in part (today: yes, with the left-out count in each step).
- Whether to run the v4.33.1 catalogue on v4.36 after porting the statements, which would give six
  counted kernels instead of two.

## Local machine

| Path | Holds |
| --- | --- |
| `/home/claude/qed-tools/src/lean4export`, `src/lean4lean` | pinned checkouts and their builds for v4.33.1 (lean4lean is a counted kernel) |
| `/home/claude/qed-tools/qed-export-4.33/bin`, `qed-export-4.36/bin` | the exporters the environments use (build directories removed) |
| `/home/claude/qed-tools/envs` | environment and reference files |
| `/home/claude/qed-tools/pg` | the Postgres on port 5433 with the e2e data |
| `/home/claude/qed-tools/blobs` | logs, attestations and exports of local runs |
| `/home/claude/qed-tools/log-key.txt` | the local log signing seed (test only) |
| `/home/claude/qed-tools/projects/demo`, `witness/` | the demo project and the witness run |
