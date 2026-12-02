# Architecture

Status: draft of 2 Dec 2026. Decisions in `docs/decisions/`.

## The unit of the registry

| Thing | What it is | URL |
| --- | --- | --- |
| Source | Where candidates come from: a library (Mathlib), a catalogue (Left to Solve), a feed (Palomar), direct submissions | `/s/{source}` |
| Project | A Lean project: a git repository with a `lean-toolchain` and a Lake manifest | `/p/{project}` |
| Build | A project at one commit, built in one environment | `/p/{project}/b/{commit}` |
| Declaration | One theorem, lemma or definition in a build, with its exact type, axioms and source position | |
| Theorem | The stable page for a named result in a project, across builds | `/t/{project}/{Lean.Name}` |
| Pair | A challenge (a statement file) and a solution (a proof file) checked against it, as Left to Solve, Palomar and bounties use them | `/t/{project}/{Lean.Name}` too |
| Verification | One run of the verifier on a build or a pair, with every kernel's verdict | `/v/{id}` |
| Log entry | The sealed attestation of a verification, chained to the one before | `/log/{seq}` |

A theorem is listed when its latest verification passed. Its page shows that verification, the
earlier ones, and the environment each ran in.

## What a verification checks

1. **Sandboxed build.** The project is fetched at its commit; Lake resolves dependencies from the
   manifest with network access limited to the git hosts and the Mathlib cache; the build runs with no
   network, as an unprivileged user, under gVisor and bubblewrap, with CPU, memory, time and disk
   limits. Building runs the project's own code (lakefiles, macros, `initialize`), so nothing the
   build prints or writes is trusted.
2. **Export.** `lean4export` writes the compiled environment of each module. The export is the object
   every later step reads.
3. **Kernel replay.** Every kernel QED runs re-checks every declaration of the export, each in its own
   sandbox: Lean's kernel, Lean's kernel in paranoid mode, nanoda, lean4lean, con-leche and con-ron
   (the five external kernels Lean bundles from v4.36, per PISA's acceptance docs). A declaration
   passes only if all of them accept. A kernel that cannot run is a fault, never a pass.
4. **Axioms.** For each theorem, the transitive set of axioms. Only `propext`, `Classical.choice` and
   `Quot.sound` count as proved; anything else is listed and the theorem is marked conditional.
5. **Pairs.** For a challenge and a solution, `lake comparator` with the six kernels: the solution
   proves each challenge theorem with the same statement, and the definitions those statements use are
   unchanged.

The worker trusts only what it reads from the export and the kernels' exit codes, and records the
image digests of every component.

## Components

```
            qed.so ──▶ Traefik ──▶ qed-web (2+) ──▶ Postgres (CloudNativePG)
                                       │                  ▲
                                       ▼                  │
                                  PISA server ◀── qed-worker ──▶ Kubernetes Jobs (qed-verify, gVisor)
                                       │
                                  PISA workers (per environment, KEDA)      Object storage: exports, logs
```

- `qed-web`: SSR pages, `/api/v1`, `/mcp`, sitemaps, Atom feeds, SVG badges, Open Graph images.
- `qed-worker`: ingest adapters on schedules, the job queue in Postgres (`FOR UPDATE SKIP LOCKED`),
  verification orchestration, sweeps on new Lean releases, signing the log head every hour.
- PISA (`aqora-io/pisa`, Apache-2.0/MIT): checks of single files and pairs, proof search and
  declaration search over Mathlib, Physlib and CSLib, comparator acceptance.
- `qed-verify` jobs: whole-project builds and replays that are too large for a PISA check.

## Sources, first wave

Mathlib, Physlib, CSLib (each release tag), Left to Solve (22,417 proofs), formal-conjectures (solved
statements), Erdős problems with Lean proofs, Palomar entries (their public repositories, verified
again by QED), OpenAI's Navier–Stokes and Euler repositories, the Equational Theories Project, FLT,
Carleson, sphere packing, PFR, Lean Pool, and Reservoir packages. Direct submissions: a repository URL
and commit, or a challenge and a solution, through the site, the API or MCP.

## Hosting

Kubernetes on Hetzner, defined in `stubbi/cloud` (`deploy/apps/qed`, `infra/`). DNS zones `qed.so`
and `qed.show` in Hetzner DNS through OpenTofu; `qed.show` redirects to `qed.so`.
