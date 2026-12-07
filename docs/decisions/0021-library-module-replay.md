# 0021: Library environments replay the run's modules

Status: accepted, 7 Dec 2026. Amends ADR 0008 (decision 1, the profile a library is bound to) and
ADR 0019. Follows ADR 0005, decision 6.

## Context

ADR 0005 gave the core v4.33.1 environment whole-closure replay (`fresh`): each counted kernel
imports `QedRoot`, which imports the run's modules, and replays every constant Lean's import loaded
into an empty environment. It said the Mathlib environment keeps module replay, "since `--fresh`
would replay Mathlib in every run and was not measured there". `docs/verification.md` says the same:
with a library, the counted kernels replay the challenge's and the solution's own declarations on top
of their imports' compiled modules.

ADR 0008 then bound every library image to the current core profile for the same Lean build. For
v4.33.1 that profile is `v4.33-fresh+v4.36-advisory`, so the first library environment,
`v4.33.1-fc-9097e2f9` (Mathlib 0df444a3 and Formal Conjectures 9097e2f9), ran both counted kernels
in `fresh` mode.

Measured in production on 7 Dec 2026, on the first pair of a 92-proof batch (one statement module,
`OMAStatements.S_mo_327780`, which imports Formal Conjectures and so most of Mathlib), on the QED
Lean pool (gVisor, limit 2 CPU and 14 GiB):

| Step | Wall time |
| --- | --- |
| `build:challenge`, `export:challenge`, `build:solution`, `export:solution`, `check:modules`, with staging | 6 min 28 s |
| `kernel:lean-4.33.1`, `leanchecker --fresh QedRoot` | stopped at the step limit, 30 min, one CPU, 8 to 11 GiB |

`leanchecker --fresh` takes one module and runs on one thread. It did not finish within the 30
minutes a step may run, so the run faulted and was queued again, and so will every other pair in
the library. lean4lean's `--fresh` replay, the second counted kernel, was slower than `leanchecker`
on every closure ADR 0005 measured. The batch holds 92 pairs.

Most of that work checks the same thing in every run: the library's own declarations, which QED
built from source into a digest-pinned, read-only image (ADR 0019).

## Decision

1. A library environment takes the core profile of its Lean build with each `fresh` counted kernel
   in module replay (`Environment::library_profile`): the same binary, without `--fresh`, given the
   run's modules (`leanchecker M…`, `lean4lean M…`). The kernel keeps its name, family and whether
   it counts. The profile's name says so: `v4.33-fresh+v4.36-advisory` becomes
   `v4.33-module-replay+v4.36-advisory`. Every other kernel, and every profile without a `fresh`
   kernel (v4.36), is unchanged. The core environment keeps `fresh`.
2. Module replay keeps ADR 0005's checks for compiled modules: the run brings none, `check:modules`
   refuses a module whose names and constants disagree, a run module cannot take a library root,
   and every run module (each challenge module and the solution) is replayed by both counted
   kernels.
3. The library's modules are taken as given in a run. They rest on QED's own build from source, by
   the Library images workflow's identity, and on the environment replay (`qed-verify env-replay`),
   which replays every module under the library's roots once with every counted kernel. Until a
   passing replay is recorded for an environment, its library declarations rest on that build, as
   `docs/verification.md` ("What cannot be made secure here") already says of the module-replay
   profile.

## Consequences

- A pair's counted kernels load the library's compiled modules and replay only the run's own
  declarations, so their time depends on the run, not on Mathlib.
- Attestations of library runs name `v4.33-module-replay+v4.36-advisory`, and each kernel step
  records `input: module`. Earlier `fresh` runs in the library keep their attestations.
- The environment replay of `v4.33.1-fc-9097e2f9` is still to be run and recorded. It replays every
  Mathlib and Formal Conjectures module, which takes longer than one step may run, so it is split by
  module root into steps of their own; making it automatic when a library is admitted is follow-up
  work.
- A forged module in a library image would pass module replay until the environment replay runs.
  Producing one needs the signing identity of the Library images workflow, which also gates the
  verifier image.
