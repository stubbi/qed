# 0021: Library environments replay the run's modules

Status: accepted, 7 Dec 2026. Amends ADR 0008 (decision 1, the profile a library is bound to),
ADR 0019 and ADR 0005 (what the environment replay covers). Follows ADR 0005, decision 6. ADR 0022
amends decision 1: the two programs find their modules without listing the search path. ADR 0026
amends it again: a capable counted kernel can replay all of a run's modules in one process with
shared imports, each module against the environment of its own imports. This requires a trusted
rollout opt-in; the default and the older descriptors keep the process-per-module command. ADR 0048
implements decision 3's environment replay: a library image's own modules, replayed root by root,
and the replay set a run names. Amended 19 Dec 2026: a module may declare a name its imports have
only as the same theorem, which its replay leaves out (stubbi/qed#176, "What the run takes as
given"). Amended again 19 Dec 2026 by ADR 0058, on the owner's decision of that day ("we can trust
them. no need to re verify them"): a run on a library image QED takes as given counts its kernels
without a replay (decision 3), and its attestation names the image and that it was taken as given.
Library constants rest on QED's own build of the pinned sources, which Lean's kernel checked at
build time; QED's counted kernels do not check them again (ADR 0058). ADR 0058 also removes the
replay of library images that ADR 0048 ran: QED replays no library any more, so on any other image
a run's kernels count only if it was recorded naming a sealed set.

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

Most of that work checks the same declarations in every run: the library's.

## Decision

1. A library environment takes the core profile of its Lean build with each `fresh` kernel in module
   replay (`Environment::library_profile`; in v4.33.1 both `fresh` kernels count): the same binary,
   without `--fresh`, run once for each of the run's modules, one after another (`leanchecker M`,
   `lean4lean M`). Given several
   modules, both replay them in one process at the same time, and each import after the first is
   read into memory instead of mapped: two modules that import Formal Conjectures took more than
   5.8 GiB and were killed, one took 5.3 GiB. The kernel keeps its name, family and whether it
   counts. The profile's name says so: `v4.33-fresh+v4.36-advisory` becomes
   `v4.33-module-replay+v4.36-advisory`, and each kernel step records `input: module` and a note
   that the run took the library's compiled modules as given. Every other kernel, and every profile
   without a `fresh` kernel (v4.36), is unchanged. The core environment keeps `fresh`.
2. Module replay keeps ADR 0005's checks for compiled modules: the run brings none, `check:modules`
   refuses a module whose names and constants disagree, a run module cannot take a library root, a
   project's module in parts faults the run, and both counted kernels replay every run module (each
   challenge module and the solution, or a project's modules and fetched packages).
3. A run that took a library's compiled modules as given lists nothing
   (`listing::took_library_as_given`, now `listing::library_without_basis`, ADR 0058): its
   declarations are judged with no counted kernel, so they
   are `unchecked`. Its verdict, its attestation and its private batch evidence are recorded as for
   any run. A declaration in such an environment is listed only once QED records, in the run's
   attestation, a passing environment replay of that library image with the run's kernel profile.
   That record does not exist yet. A counted kernel step in a library environment that does not
   record `input: export` or `input: fresh` is treated the same way.
4. Such an environment gets no environment sweep. Its runs list nothing, and a pass there would
   become the candidate's pass environment, so a rejection in the environment of its listing would
   no longer take the listing back.

## What the run takes as given

The library's compiled modules and the toolchain's (`Init`, `Std`, `Lean`, `Lake`), which `fresh`
replayed in every run, and Lean's reader of compiled files. The toolchain's modules come from the
checksum-pinned Lean release in the verifier image. The library's modules come from the Library
images workflow's build from source (ADR 0019). That build runs the code of every pinned package and
of ProofWidgets' npm tooling with write access to the build tree, so a module in the image rests on
those sources at their pins, their build tooling and the build runner, as well as on the workflow's
signing identity.

A run's module replays into the environment of its imports, so a name it shares with them is taken
from the imports. Until 19 Dec 2026 Lean's replay did not check a theorem of the run whose name,
type, universe parameters and `all` an import had, whatever its proof, and Lean's import then kept
the run's copy for every importer (stubbi/qed#176); lean4lean refused every such name, the honest
duplicates of the module system too. Both counted module kernels now leave out a theorem that is
the same as the imported one in its value as well, and refuse any other constant whose name the
imports have (`QedModules.toReplay`, `docs/verification.md`). What the run takes from its imports
for that theorem is a copy equal to one a replay checked, or to the toolchain's.

## Consequences

- A pair's counted kernels load the library's compiled modules once per run module and replay that
  module's own declarations. Measured outside the cluster (2 CPU, 8 GiB, no gVisor) on two pairs of
  the batch, with the library image and the verifier image of production:

  | Pair | Run modules | `leanchecker` | lean4lean | Peak memory of one process |
  | --- | --- | --- | --- | --- |
  | `mo-327780`, the pair above | 2 | 21 s | 9 s | 5.3 GiB |
  | an Erdős 142 reduction | 8 | 2 min 36 s | 43 s | 5.1 GiB |

  Most of that memory is the library's compiled modules, mapped from the image.
- A pair in `v4.33.1-fc-9097e2f9` gets a verdict within the step limit and is not listed. Each run
  module loads the library again, about 20 s for `leanchecker` on 2 CPU, so a project whose own and
  fetched modules number more than about 80 reaches the 30-minute limit and faults. Earlier `fresh`
  runs in the library keep their attestations.
- Such a run's declarations are `unchecked`, and one whose proof is `sorry` is `incomplete`, since
  an open statement also needs the listing rule's kernels. For an `unchecked` theorem, the page and
  the API's `note` say that the library has not been replayed; `kernel_verdicts` shows what each
  kernel did. An `incomplete` one says only that its proof uses `sorry`.
- The daily sample re-checks a listing in the environment it was listed in. A listing made by a
  `fresh` run in a library environment would be withdrawn by its next re-check there. None exists
  in `v4.33.1-fc-9097e2f9`: every `fresh` run there faulted.
- A module kernel that cannot read a module (`leanchecker` exits 1 with "Could not find any oleans
  for: M") is recorded as a rejection, as before this change; it fails closed.
- Listing needs an environment replay that the run can name. Today `qed-verify env-replay` cannot
  provide one: it reads an environment file, while a library's profile exists only in the worker;
  it runs neither `qed-modcheck` nor the single-part check on library modules; its record names no
  image digest or kernel profile; and the environment's row keeps one replay, while Mathlib needs
  several steps, split by module root, to stay within the step limit. Each of these is follow-up
  work (stubbi/qed#158). Until it is done, no declaration of a run that took a library as given is
  listed. A library environment whose counted kernels read exports (v4.36; none exists yet) would
  check the library declarations each run uses, in the run, and list as usual.
