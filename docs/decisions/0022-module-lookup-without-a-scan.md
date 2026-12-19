# 0022: Module replay finds its modules without listing the search path

Status: accepted, 7 Dec 2026. Amends ADR 0021, decision 1 ("the same binary"), and ADR 0005: the
core environment's `fresh` kernels run as the same builds. ADR 0026 amends decision 1: each program
has a second change, one import for several modules.

## Context

ADR 0021 made the counted v4.33.1 kernels replay a library environment's runs module by module:
`leanchecker M` and `lean4lean M`, one process per module. Both programs take `M` as a prefix. They
find the modules it covers by listing every `.olean` of the whole search path and resolving the real
path of each file against every directory of the search path (`SearchPath.findAllWithExt`, then
`searchModuleNameOfFileName`, which calls `realpath` twice per try). With the search path of
`v4.33.1-fc-9097e2f9` (Mathlib, Formal Conjectures and their dependencies) that is about a million
`readlink` calls before the first declaration is checked.

Natively those calls cost several seconds: the patched programs (under Consequences) take 7.6 s and
8.8 s less than the native rows below. Under
gVisor each one is a trap into the sandbox's kernel. Issue #163 measured 121 to 133 s per replayed
module in production, pod start included.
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
2. The change is a patch per program (`deploy/lean/replay/*.patch`). `git apply` refuses a hunk
   whose context lines changed, so a toolchain or lean4lean commit that changes the code around the
   lookup stops the image build. Code that only moved within the file still applies. The build then
   runs `deploy/lean/replay/same-modules.sh` against the upstream program: on the toolchain's own
   modules (a name with modules under it, a name with only a directory, a single module, a fresh
   replay), on two packages compiled into two search-path directories (one nested two deep in the
   second directory), and on a name with no modules. The sorted output and the exit code must be the
   same, upstream must succeed on every target but the last and fail on it, and each positive
   target must replay at least one module. Otherwise the build stops.
   `scripts/tests/test_replay_lookup.py` runs the comparison with stand-in programs and checks that
   both call sites stay.
3. The v4.36 profiles do not change. Their kernels read exports.

## Consequences

- Measured with the patched programs on the same machine: `Mathlib.Algebra.Group.Basic` under runsc
  takes 2.3 s (`qed-leanchecker`) and 2.0 s (`qed-lean4lean`). Natively, on the production pair's
  modules, `OMAStatements.S_mo_327780` takes 3.1 s and 3.2 s, and `QedSubmission` 2.5 s
  (`qed-lean4lean`, from 3.8 s). Both give the same results as upstream, and lean4lean's count of
  checked declarations is the same (8 and 31). `leanchecker` prints no count.
- Names come from paths without `realpath`. A module directory that is a symbolic link gets the name
  of the link, where upstream would resolve it, and a search path directory inside another would
  name its modules from the outer one upstream. QED's search paths have neither: the toolchain, each
  package's build directory and the run's own directories.
- The attestation's tools name the new binaries with their hashes, and each kernel's `from` says
  the module lookup is QED's. `qed-leanchecker` is a static Lake build against the toolchain's
  libraries, where the release's `leanchecker` links their shared copies. The sources and the
  release are the same. lean4lean was a static Lake build before.
- The verify image grows by `qed-leanchecker`, a static 231 MB binary (about 58 MB compressed).
  The release's `leanchecker` links the toolchain's shared libraries and is 50 KB.
  `qed-lean4lean` takes the place of `lean4lean`, which was as large.
- The change sits in the counted kernels' programs, outside their kernels. A lookup that missed a
  module would replay fewer. A run names each of its modules exactly, and a name the lookup does not
  find fails the step as it did before. The environment replay uses prefixes, which the build-time
  comparison covers for the cases above. A name with a numeric component is refused: no module file
  has one.
