# Engine status

2 Dec 2026, branch `engine`. What is built, what was measured, and what remains. The design is in
[verification.md](verification.md).

## Built

| Area | Where | State |
| --- | --- | --- |
| Export reader and hashes (type, closure, statement, local; Tarjan SCCs; bounded parser) | `crates/qed-verify/src/export.rs` | built, unit tested |
| Core check against the toolchain's `Init`, pair check, same-name check, listing with status | `crates/qed-verify/src/analysis.rs` | built, tested by the attack corpus |
| Pipelines for pairs and projects as ordered steps, live logs, measuring shim, sealed outputs | `crates/qed-verify/src/pipeline.rs`, `local.rs` | built, run end to end |
| Per-toolchain kernel profiles; restricted exports for kernels that decline non-standard axioms | `crates/qed-verify/src/env.rs` | built, measured |
| `qed-export` for v4.33.1 and v4.36.0 | `deploy/lean/` | built and used |
| Attestation v3, canonical JSON, hash-chained log, Ed25519 heads, Rekor client and fake | `crates/qed-core/src/{attestation,canonical,log,rekor}.rs` | built, unit tested; Rekor never called |
| Blob store (local, S3) with log capture and truncation | `crates/qed-core/src/blob.rs` | built; S3 adapter not run against a bucket |
| Witness protocol: keys, signed runs, verification, agreement | `crates/qed-core/src/witness.rs`, `db/witness.rs`, `qed-verify witness` | built, run once locally |
| Migration `0002_engine.sql`; queue, registry, runs, recording, log check, lookup by hash | `migrations/`, `crates/qed-core/src/db/` | built, tested against Postgres 16 |
| Worker: job loops per cost class, leases, backoff, fault retries, head signing, sweeps, metrics | `crates/qed-worker/src/` | built, run locally |
| Kubernetes executor (one pod per step) | `crates/qed-worker/src/kube.rs` | built, pod spec unit tested; never run on a cluster |
| Ingest: statement catalogue, release tags, generic repository, Reservoir index, comparator configs | `crates/qed-worker/src/ingest/` | catalogue run on 30 pairs; others unit tested only |
| PISA client behind a port, off by default, never a verdict source | `crates/qed-worker/src/pisa.rs` | built with a fake; not deployed |
| Images | `deploy/worker`, `deploy/verify` | written with pinned digests; not built (no container runtime here) |

## Measured

**Kernel profiles.** v4.36.0: six kernels and `lake comparator`, all counted. v4.33.1: the
toolchain's `leanchecker` and lean4lean built at `61ff34d`, by module replay, counted; the v4.36
kernels and comparator advisory. On the full v4.33.1 `Init` export (57,972 declarations), the v4.36
`leanchecker`, `leanchecker-paranoid`, `con-leche` and `con-ron` accept; `lean4lean --import` rejects
(`Decidable.intro` unknown) and `nanoda` panics. Details in verification.md.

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

**Catalogue end to end.** 30 pairs were ingested from the statement catalogue into `catalogue-a`;
the worker drains them one at a time. At the time of writing: see the query below, as the drain is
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
| `qed-worker` (ingest adapters, layout, pod specs, config) | 18 | |

**Attacks.** All 49 pass on v4.33.1 (`env-test-v4.33.1-core.json`): every attack ends non-pass
with the reason its test names; the good proof, the disproof and the hostile statement with a good
proof pass. 26 prototype attacks, 7 proofs of concept and 3 scratch files of the first review, 9 new
attacks (n01 to n09), and 4 plain fixtures. The corpus was not run on the v4.36 profile.

## Remaining

1. **Project dependencies.** A project whose manifest lists packages faults at `fetch:source`. The
   dependency fetch step (Lake materialising the manifest with network to the git hosts, then the
   Mathlib cache) is designed, not built. Until it is, Mathlib, Physlib and CSLib releases and
   Reservoir packages are ingested but cannot pass.
2. **Environment replay** for the module-replay profile (every library module of the environment
   replayed once by the counted kernels). Until then, v4.33.1 library declarations rest on the
   environment's compiled modules.
3. **Comparator on v4.33.1 exports** rejects with `Const not found in challenge 'semiOutParam'` (seen
   on `oeis-a373561`). It is advisory there. The primitives passed with `--also` need the core
   constants the solution's closure uses.
4. **Scale.** Declarations are inserted row by row; batch inserts (`unnest`) and statement
   deduplication by hash are not done. XL parking exists; nothing runs XL.
5. **Not wired:** the Kubernetes manifests in `stubbi/cloud`, the public log mirror, a QED-operated
   second witness (supported by `--qed-operated`, not run), Rekor against the public instance.

## Standards not met yet

- `cargo deny check`: not run; `cargo-deny` is not installed here and there is no `deny.toml`.
- sqlx compile-time checked queries: queries are checked at run time by tests against Postgres.
  Compile-time checking needs `cargo sqlx prepare` and a committed `.sqlx/`.
- Observability is partial: JSON logs and Prometheus metrics exist; no OpenTelemetry traces.
- Property tests: canonical JSON and the export parser have unit tests, no property tests yet.
- Images: not built, so no SBOM or signature exists yet.
- 23 `unwrap` or `expect` calls remain outside tests in the engine crates. Each sits on an
  invariant checked nearby (a mutex lock, a name looked up just after it was found, a metric
  definition), but the standard asks for errors instead. Not done.

## Open decisions

- AGENTS.md names PISA for checks and comparator acceptance; ADR 0001 records why every verdict comes
  from `qed-verify` instead. AGENTS.md and `docs/architecture.md` need the lead's update.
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
