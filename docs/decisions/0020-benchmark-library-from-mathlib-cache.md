# 0020: A benchmark library from Mathlib's build cache

Status: accepted by the owner, 7 Dec 2026. A departure from ADR 0005, decision 2, for one named
environment. ADR 0019's source-built library stays the qualified one.

## Context

The first source build of `v4.33.1-fc-9097e2f9` on a hosted 4-vCPU runner takes about five hours:
8,311 Mathlib modules, then about 2,190 Formal Conjectures modules, each of which imports all of
Mathlib. That is close to the job's 350-minute limit. The owner wants the private Left to Solve
batch benchmark (ADR 0017) to run now, not after that build.

## Decision

Add the recipe `v4.33.1-fc-9097e2f9-mlcache`. Its fetch step takes Mathlib and its packages from
Mathlib's published build cache (`lake exe cache get`) at the pinned Mathlib commit, then builds from
source, with network on, the Formal Conjectures modules its `targets.txt` lists: the shared
libraries and the four problems the first benchmark cohort imports. A run that imports another
problem fails in this environment; the source-built one has them all. Its offline build step only checks that
`lake --no-build build` has nothing left to do and writes `library.json`. The image is built,
published and signed by the same `Library images` workflow.

- The environment id ends in `-mlcache`, so every attestation of a run in it names it. Nothing
  else changes on the trusted side: the worker reads the library the same way.
- Runs in it rely on Mathlib's cache for the modules the counted kernels take as given
  (ADR 0005). Its verdicts are for the private benchmark. They are not published as QED-built
  until a run in the source-built `v4.33.1-fc-9097e2f9` confirms them.
- The workflow's concurrency group is per environment, so this build does not wait for the
  source build that is already running.

## Consequences

The benchmark can start about an hour after this merges. The source-built library still has to
finish, be admitted and replace this one before any Left to Solve result is listed.
