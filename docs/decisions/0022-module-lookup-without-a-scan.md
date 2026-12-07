# 0022: Module replay finds its modules without listing the search path

Status: accepted, 7 Dec 2026. Amends ADR 0021, decision 1 ("the same binary").

## Context

ADR 0021 made the counted v4.33.1 kernels replay a library environment's runs module by module:
`leanchecker M` and `lean4lean M`, one process per module. Both programs take `M` as a prefix. They
find the modules it covers by listing every `.olean` of the whole search path and resolving the real
path of each file against every directory of the search path (`SearchPath.findAllWithExt`, then
`searchModuleNameOfFileName`, which calls `realpath` twice per try). With the search path of
`v4.33.1-fc-9097e2f9` (Mathlib, Formal Conjectures and their dependencies) that is about a million
`readlink` calls before the first declaration is checked.

Natively those calls take about a second. Under gVisor each one is a trap into the sandbox's kernel.
Measured on 7 Dec 2026:

| Where | Command | Wall time |
| --- | --- | --- |
| Production, pair `pr-219681` of batch 3fb11293 | `kernel:lean-4.33.1`, 2 modules | 255 s |
| Production, same pair | `kernel:lean4lean-4.33.1`, 2 modules | 215 s |
| 2 vCPU VM, native, warm page cache | `leanchecker OMAStatements.S_mo_327780` | 10.7 s |
| same | `lean4lean OMAStatements.S_mo_327780` | 12.0 s |
| same, runsc 20261012.0, library as a bind mount | `leanchecker Mathlib.Algebra.Group.Basic` | 28.8 s (native 1.6 s) |
| same | `lean4lean Mathlib.Algebra.Group.Basic` | 24.6 s (native 2.0 s) |

A system call trace of the runsc case (`--strace`) shows about 1.3 million `readlink` calls, from
`realpath` on every component of every `.olean` path, before the first module is mapped. The import
itself, about 4,400 fixed-address `mmap` calls, took under 3 s.

## Decision

1. The counted v4.33.1 kernels run as `qed-leanchecker` and `qed-lean4lean`: the toolchain's own
   `src/lean/LeanChecker.lean` and lean4lean's `Main.lean` at 61ff34d, each with one change. The
   modules a target covers come from `QedModules.under` (`deploy/lean/replay/QedModules.lean`): the
   target's own `.olean` and every `.olean` in the target's directory, in each directory of the
   search path. Everything else of the two programs stays: their flags, the prefix meaning of a
   target, `--fresh`, the replay code (`Lean.Replay`, `Lean4Lean.Replay`), the kernels, the output
   and the exit codes.
2. The change is a patch per program (`deploy/lean/replay/*.patch`) that `git apply` applies without
   fuzz, so a toolchain or lean4lean commit whose code moved stops the image build. The build then
   runs `deploy/lean/replay/same-modules.sh` against the upstream program on the toolchain's own
   modules: a target with modules under it, one whose name has only a directory, a single module, a
   fresh replay and a name with no modules. The sorted output and the exit code must be the same, or
   the build stops.
3. The v4.36 profiles do not change. Their kernels read exports.

## Consequences

- Measured with the patched programs on the same machine: `Mathlib.Algebra.Group.Basic` under runsc
  takes 2.3 s (`qed-leanchecker`) and 2.0 s (`qed-lean4lean`). Natively, on the production pair's
  modules, `OMAStatements.S_mo_327780` takes 3.1 s and 3.2 s, and `QedSubmission` 2.5 s
  (`qed-lean4lean`, from 3.8 s). Both report the same results and the same declaration counts as
  upstream (8 and 31 declarations).
- Names come from paths without `realpath`. A module directory that is a symbolic link gets the name
  of the link, where upstream would resolve it, and a search path directory inside another would
  name its modules from the outer one upstream. QED's search paths have neither: the toolchain, each
  package's build directory and the run's own directories.
- The attestation's tools name the new binaries with their hashes, and each kernel's `from` says
  the module lookup is QED's.
- The change sits in the counted kernels' programs, outside their kernels. A lookup that missed a
  module would replay fewer. A run names each of its modules exactly, and a name the lookup does not
  find fails the step as it did before. The environment replay uses prefixes, which the build-time
  comparison covers.
