# Architecture

Status: draft of 2 Dec 2026. Decisions in `docs/decisions/`.

## The unit of the registry

| Thing | What it is | URL |
| --- | --- | --- |
| Source | Where candidates come from: a repository the operator declares (`QED_PROJECTS`), a client's verification batch through the API (ADR 0017), an upload from the workspace. Internal | |
| Project | A Lean project: a git repository, or a directory of one (ADR 0009), with a `lean-toolchain` and a Lake manifest. Internal; its slug is the first part of a theorem's address | |
| Build | A project at one commit, built in one environment. Internal | |
| Declaration | One theorem, lemma or definition in a build, with its exact type, axioms and source position | |
| Theorem | The stable page for a named result in a project, across builds | `/{owner}/{repo}/{Lean.Name}` |
| Pair | A challenge (a statement file) and a solution (a proof file) checked against it | `/{owner}/{repo}/{Lean.Name}` too |
| Verification | One run of the verifier on a build or a pair, with every kernel's verdict | `/runs/{id}` |
| Log entry | The sealed attestation of a verification, chained to the one before | `/api/v1/log/entries/{seq}` |

A theorem is listed when its latest verification passed. A failed QED re-check of the same commit
or pair in the same environment takes the listing back; a fault, or a run in another environment,
changes nothing (`docs/verification.md`, "Re-verification"). Its page shows that verification, the
earlier ones, and the environment each ran in.

## What a verification checks

1. **Sandboxed build.** QED fetches the project at its commit. Lake resolves dependencies from the
   manifest with egress limited to the hosts named in the fetch policy. QED builds each package the
   environment lacks from source (ADR 0005). The build runs as an unprivileged user in its own
   gVisor pod, with network access denied and limits on memory, time and disk (ADR 0006).
   Building runs the project's own code, including lakefiles, macros and `initialize`.
   The worker treats its output as untrusted.
2. **Export.** `lean4export` writes the compiled environment of each module, as Lean's import loads
   it. The trusted side and the export kernels read the export. On v4.33.1 the counted kernels read
   the compiled modules, after `qed-modcheck` has refused any module whose names and constants
   disagree (ADR 0005).
3. **Kernel replay.** From Lean v4.35 every kernel QED runs re-checks every declaration of the
   export, each in its own sandbox: Lean's kernel, Lean's kernel in paranoid mode, nanoda,
   lean4lean, con-leche and con-ron (the five external kernels Lean bundles from v4.35, per PISA's
   acceptance docs). The lean4lean and con-leche these releases ship are not built for them.
   v4.35.0 counts QED's builds of the last lean4lean and con-leche commits for v4.35.0 instead, and
   runs its nanoda as advisory, so five kernels count. v4.36.0 still counts the shipped lean4lean
   (a recorded defect) and con-leche. On v4.37.1, which no lean4lean or con-leche commit targets,
   both are advisory and four kernels count. On v4.35.0 and v4.37.1 a listing also needs two counted families
   that read the export with different code. On v4.33.1 two kernels count, Lean's checker and lean4lean, replaying every
   module the run wrote (in the core environment, its whole import closure); the v4.36 kernels run
   beside them and are shown as advisory. A declaration
   is verified when every counted kernel accepted it; a conditional one rests on axioms some
   kernels decline (`docs/verification.md`, "Kernels per toolchain" and "Listing"). A kernel that
   cannot run is a fault, never a pass.
4. **Axioms.** For each theorem, the transitive set of axioms. Only `propext`, `Classical.choice` and
   `Quot.sound` count as proved; anything else is listed and the theorem is marked conditional.
5. **Pairs.** For a challenge and a solution, QED's own statement check, and `lake comparator`
   where the toolchain's profile counts it: the solution proves each challenge theorem with the
   same statement (or its negation, a disproof), and the definitions those statements use are
   unchanged.

The worker trusts only what it reads from the export and the kernels' exit codes, and records the
image digests of every component.

## Components

```
     qedsquare.com ──▶ Traefik ──▶ qed-web (2+) ──▶ Postgres (CloudNativePG)
                                                          ▲
                                                          │
                                                     qed-worker ──▶ Kubernetes Jobs (qed-verify, gVisor)
                                                          │
                                                          ▼
                                                     Object storage: exports, logs
```

- `qed-web`: SSR pages, `/api/v1`, `/mcp`, sitemaps, Atom feeds, SVG badges, Open Graph images.
- `qed-worker`: the projects declared in `QED_PROJECTS`, the job queue in Postgres (`FOR UPDATE SKIP LOCKED`),
  verification orchestration, re-verification sweeps (once per new environment unless its runs
  take a library as given, a daily sample,
  and a retry of faulted runs every six hours and when a new worker or verifier starts), and
  `publish` jobs that check a public repository at a commit for batch items and publish their
  private verifications (ADR 0045).
  It parses what verification steps return and, in production, holds no signing key.
- `qed-signer` (`qed-worker sign`): signs the log head every hour and anchors it in Rekor. It is
  the only process with the key. It re-checks the chain and every head it anchors before it signs
  (ADR 0015).
- Each of these connects to Postgres with a role of its own (ADR 0016). The worker may append
  verdicts and log entries and never change them; only the signer may append heads, anchors and
  keys; the site writes no evidence. `qed-worker migrate`, run as the owner by a Job, is the only
  process that changes the schema.
- `qed-verify` Jobs run each command in its own gVisor pod on the `qed-lean` nodes.
  The pod is the step's sandbox (ADR 0006). Its containers receive neither a service account
  token nor a Secret. The verifier image is public and pinned by digest (ADR 0007).
- PISA (`aqora-io/pisa`) is not part of the launch. Its workers run submitted code in a long-lived
  container that also holds their database credentials, so a hostile submission could change other
  checks. It can return for fast checks and search once a per-check sandbox is qualified under
  gVisor, behind the PISA port in qed-worker, and never as the only check behind a verdict.

## Sources, first wave

Breadth first: every theorem in Mathlib, Physlib and CSLib at each release tag, and every package in
Reservoir with an open licence. Then public repositories with large results, such as FLT, Carleson,
sphere packing, PFR, the Equational Theories Project and the Navier–Stokes and Euler repositories.
docs/sources.md lists each source with its licence, size and cost class. The worker has no
importers (ADR 0043). A client can verify a source's proofs through the verification-batch API
(ADR 0017), but those results stay private until its publication step exists. Until then a project
from an outside source reaches a public listing only when the operator declares it in
`QED_PROJECTS`. Contributors upload Lean source to private drafts through the browser workspace,
CLI or API.

## Hosting

Kubernetes on Hetzner, defined in `stubbi/cloud` (`deploy/apps/qed`, `infra/`).
QED's domains use Namecheap BasicDNS. Expected records live in
`stubbi/cloud:deploy/apps/qed/dns.yaml` and a scheduled check detects drift.
`qedsquare.com` is canonical; the other purchased names forward there.
