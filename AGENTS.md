# AGENTS.md

Guidance for people and coding agents working on QED. `CLAUDE.md` links here.

## What QED is

QED (`https://qed.so`) is the registry of record for Lean-verified results: mathematics, physics,
computer science, anything that builds in Lean 4. Every entry on the site was verified by QED itself.
A source's own claim that something compiles is never enough to list it.

## Principles

When two of these pull in different directions, the earlier one wins.

1. **Only what we verified.** An entry is public only after a QED verification passed: a sandboxed
   build, an export of the compiled environment, a replay through every kernel QED runs, and an
   axiom check. Anything else (queued, failed, imported claims) is labelled as such and is never
   indexed by search engines.
2. **The Lean statement is the claim.** QED shows exactly what Lean checked. It does not judge whether
   a formal statement means what its authors say in prose, and no page may suggest that it does.
   Author descriptions are labelled as the author's.
3. **No human in the loop.** Ingest, verification, listing and re-verification are automatic. A person
   may change code, configuration and policy, never a verdict.
4. **Evidence anyone can check.** Every verification produces a sealed attestation in an append-only,
   hash-chained log whose head is signed and published. Reproduction commands are on every page.
5. **People and agents are both users.** Everything the site does, the API and the MCP server do too,
   with errors that say what went wrong and what to do next.
6. **Fast is a feature.** Server-rendered HTML that works without JavaScript; one stylesheet; budgets
   are measured, not claimed.
7. **Natural, plain words.** No marketing voice, no hype, no filler. Say the thing, then stop.

## Layout

| Path | What |
| --- | --- |
| `crates/qed-core` | Domain types, database access (sqlx, Postgres), migrations, hashing, attestations, log signing |
| `crates/qed-web` | The site (server-rendered HTML), the REST API `/api/v1`, the MCP server `/mcp`, sitemaps, feeds, badges |
| `crates/qed-worker` | Ingest adapters, the job queue, verification orchestration, re-verification sweeps, log signing |
| `crates/qed-verify` | The verifier that runs inside a sandboxed job: build, export, multi-kernel replay, statement extraction |
| `migrations/` | SQL migrations, applied by `qed-core` at start |
| `web/` | Templates, the stylesheet, the few scripts, images |
| `deploy/` | Container images; the Kubernetes manifests live in `stubbi/cloud` (`deploy/apps/qed`) |
| `docs/` | Architecture, decisions (`docs/decisions/NNNN-*.md`), operations |
| `prototype/` | The first static prototype and its Python verifier, kept for reference and its attack tests |

## Commands

| Purpose | Command |
| --- | --- |
| Format, lint | `cargo fmt --all --check && cargo clippy --all-targets -- -D warnings` |
| Tests | `cargo test --all` (needs `DATABASE_URL` for database tests; `scripts/dev-db.sh` starts one) |
| Run the site | `scripts/dev.sh` |

## Rules

- `main` is production. Changes land through pull requests with green checks. Images are built from
  `main`; `stubbi/cloud` deploys them.
- A verdict is data written only by the worker from a verification run. No code path, admin tool or
  migration edits a verdict or an attestation after the fact.
- Every page and API response that shows an entry shows its verification status and the date of the
  run behind it.
- Statement fidelity is out of scope. Words such as "solves", "proves the conjecture", "true" are only
  used about the exact Lean statement.
- Accessibility: WCAG 2.2 AA. Check every UI change at 390 and 1280 px, light and dark, with the
  keyboard only.
- SEO: every public page has a canonical URL, a title that names the thing, a meta description, and
  structured data; nothing unverified is indexable.
- Commit subjects: imperative, under 72 characters, scoped (`feat(web): …`, `fix(verify): …`).
