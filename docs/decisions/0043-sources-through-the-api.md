# 0043. Outside sources arrive through the API

Status: accepted, 13 Dec 2026. The owner's decision.

## Context

The worker had five importers. Each read one outside source and stored what it found as
candidates: a statement catalogue checkout (`ingest-catalogue`), a library's release tags
(`ingest-releases`), a clone of the Reservoir index (`ingest-reservoir`), a public registry of
formalizations (`ingest-formalizations`) and the Lean solutions that a problem database links
(`ingest-linked-solutions`).

Each source added code that followed one outside format: eight modules of
`crates/qed-worker/src/ingest/` with 3,088 lines, recorded responses as fixtures, a dry run, and a
matcher from a source's toolchain to QED's environments. Three of them reached the network from the worker
process: HTTP requests to the registry and to `raw.githubusercontent.com`, and `git ls-remote` for
release tags. The production worker's egress policy (stubbi/cloud,
`deploy/apps/qed/networkpolicy-qed.yaml`, `qed-worker`) allows none of those hosts, so these
commands could run only from an operator's machine. Every change of a source's format meant a
change of the worker.

ADR 0017 already lets a client outside QED find proofs in a source and submit them as a
verification batch. A source-specific observer can live outside this repository and hold its own
credential.

## Decision

1. Remove every source importer from the worker: the five commands, their adapters, the helpers
   only they used (the HTTP fetcher and its recorded responses, the environment matcher, the
   dry-run report, the Lean text reader), and their tests and fixtures.
2. Outside sources reach QED through the verification-batch API (ADR 0017). A publication step for
   items that passed is built separately.
3. Projects the operator declares in `QED_PROJECTS`, and `qed-worker submit-project`, stay. They
   store candidates through `ingest::store` as before.
4. The database keeps everything it holds. No migration is edited or removed. Existing sources,
   candidates, provenance and catalogue items stay. `catalogue_items` has no writer now; removing
   the table would be a migration of its own.

## Consequences

- The worker has less code. No worker command calls a source's API or lists a repository's tags,
  so the worker's egress policy needs no exception for a source. Runs still fetch their projects
  from the git hosts, as before.
- Existing candidates, verifications, listings and log entries stay. Sweeps keep re-checking them.
- A new source needs an observer outside QED and a verification credential
  (`qed-worker issue-verification-token`), within the limits of that credential.
- A new release of a library reaches QED when the operator declares it in `QED_PROJECTS` or a
  client submits it through the API. Nothing reads release tags by itself.
- `docs/sources.md` keeps its research. Its measurements of the two HTTP importers are history.
