# 0026: A counted kernel step imports a run's dependencies once

Status: accepted, 7 Dec 2026. Amends ADR 0021, decision 1 (one process per module), and ADR 0022,
decision 1 (the one change to each program). It is item 3 of stubbi/qed#163, and the decision on the
counted kernels' binaries that ADR 0025 (draft, stubbi/qed#171, decision 4) leaves to its own record.
In ADR 0025's order of work it follows item 1 (#164). Of the code #167, #168 and #169 change, it
touches one function of `crates/qed-verify/src/pipeline.rs`, `module_commands`, whose call site
#169 moves, and one line of `crates/qed-verify/tests/attacks.rs`.

## Context

ADR 0021 runs each counted v4.33.1 kernel of a library environment once for each run module, one
process after another (`qed-leanchecker M`, `qed-lean4lean M`). Given several modules, both
upstream programs replay them in tasks of one process, and each task imports its module's imports
again. A compiled file that is already mapped cannot be mapped again at its address, so every
import after the first reads its files into memory: two modules that import Formal Conjectures took
more than 5.8 GiB and were killed.

Each process imports the module's Mathlib closure again. After ADR 0022 removed the search-path
scan, the counted kernel steps in production on 7 Dec 2026 (`v4.33.1-fc-9097e2f9`, gVisor) took:

| Run modules | Kernel step wall time |
| --- | --- |
| 1 | 39 s |
| 2 | 57 to 134 s |
| 3 to 4 | 178 to 214 s |
| 5 to 6 | 156 to 372 s |

Each import costs 25 to 30 s under gVisor. Over a batch of 12 pairs, the counted kernels were about
40% of all work. Before ADR 0022, #163 measured the same steps outside gVisor at 14 to 22 s a module
for `leanchecker` and 4 to 6 s for lean4lean, against about 2 minutes each inside.

## Decision

1. **One process for all of a run's modules.** Both counted kernels get every run module in one
   process: `qed-leanchecker M1 … Mn`, `qed-lean4lean M1 … Mn` (`{modules}` in the profile,
   `Environment::library_profile`). The environment replay passes its roots the same way.
2. **One import, an environment per module.** The programs replay the modules one after another.
   For each module, `QedModules.Imports.state` (deploy/lean/replay/QedModules.lean) runs Lean's
   `importModulesCore` on top of every module the process has read already, so only files new to
   the process are read. It then hands `finalizeImport` a state that lists exactly the module's
   import closure, in the order a process of its own would list it. Nothing read is freed until the
   process ends. Each module is replayed against that environment by the programs' own code
   (`Lean.Environment.replay`, `Lean4Lean.Replay.replay`). The kernels, the flags, the output and
   the exit codes stay. `leanchecker` stops at the first module that fails, as the loop of processes
   did. lean4lean goes on to the next module and reports each failure, as upstream does. Both exit
   1 when any module fails.
3. **The change is a patch per program, as in ADR 0022.** `leanchecker.patch` changes the copy of
   the toolchain's `LeanChecker.lean` in place. lean4lean's `replayFromImports` is in its library,
   which the upstream `lean4lean` the build compares against also uses, so `lean4lean.patch` adds
   `replayShared`, a copy of it with the shared import, to the copy of `Main.lean`. The build checks
   the SHA-256 of `Lean4Lean/Replay.lean` (`lean4lean-replay.sha256`) before it applies the patch,
   so a lean4lean commit that changes the copied function stops the build until someone reads it.
4. **The build compares verdicts.** After `same-modules.sh`, the build runs `same-verdicts.sh` for
   each program. It compiles the modules in `deploy/lean/replay/fixtures`, forges four of them with
   `Forge.lean`, and runs 19 cases through the upstream program with a process per module and
   through QED's build with one process. The exit codes must be equal and must be what the case
   expects. A passing case must replay the same modules, and lean4lean must count the same
   declarations. The cases: chains of 1 to 6 modules, in both orders; a diamond; three unconnected
   modules with different imports; one name in two unconnected modules; a run module that declares
   a name of a library module it does not import; a proof the kernel must reject, alone, in the
   middle of a chain and under a module that imports it; a theorem whose name and type another run
   module declares, with a wrong proof; a module whose constant refers to a library constant it
   does not import, while another run module imports it; a module whose imports declare one name
   twice; and a module with no imports, on which the two programs disagree as they did before.
   `scripts/tests/test_replay_verdicts.py` runs the comparison with stand-in programs, and
   `scripts/tests/mutate.py` checks that each weakening of the comparison, its wiring or the driver
   fails a test.
5. **The profile keeps its name.** `v4.33-module-replay+v4.36-advisory` checks the same thing.
   The binaries change, so their hashes in the attestation change, and each kernel's `from` and
   `note` say that one process replays the run's modules.

## Why each module's replay is the one a process of its own gives

A process of its own replays module M against `finalizeImport` of `importModulesCore M.imports`. The
shared state differs from that one only in what it holds besides M's closure, and
`Imports.state` leaves that out:

- **The modules.** `importModulesCore` visits the imports depth first, in the order of each import
  list, and lists each module once, after the modules it imports. `QedModules.closure` follows the
  same imports (each module's main data, `ImportedModule.mainModule?`) in the same order. On top of
  the shared state, `importModulesCore` reads every module of M's closure that is not there yet, so
  every module `closure` names is there.
- **Each module's entry.** QED calls `importModulesCore` without a `globalLevel`, so it loads every
  module at the private level: all parts, `import all`, not exported, IR loaded. Those flags do not
  depend on the path that reached a module. Two fields may: `needsIRTrans`, and the `isMeta` of the
  import that first reached the module. `finalizeImport` reads neither, except to copy `isMeta` into
  the header's module list, which name resolution and the compiler read. Neither replay reads it,
  and neither kernel does.
- **The data.** Each module's entry holds the parts read from its file. Where the address of a file
  was taken by another file first, Lean reads it into memory instead of mapping it: the same bytes.
- **What `finalizeImport` reads.** Only the listed modules. So the constant map, `const2ModIdx`,
  `quotInit` (set when M has imports), the module data and the trust level are those of a process
  of its own, and the kernel decides every declaration as that process would.

The likely design in the brief imported the union of the run modules' imports once and replayed
every module into that one environment. The questions it raises, and the answers here:

- **A superset of a module's imports.** Lean's elaborator never refers to a constant outside a
  module's imports, but a build that runs hostile code can write such a module. A process of its
  own rejects it: the constant is unknown. In one environment for all modules the constant would be
  there whenever another run module imports it, and the module would pass (case `QedU3 QedO1`).
  Here each module's environment holds its own closure and nothing else, and the module is rejected
  as before.
- **Name clashes.** `Lean.Environment.replay` skips a theorem whose name, type and universe
  parameters are already in the environment. In one environment, a run module's theorem with a
  wrong proof would be skipped when another run module declared the same theorem (case
  `QedT2 QedT1`). Two run modules that declare one name, or a run module that declares a name of a
  library module it does not import, would be rejected there and pass alone (cases `QedK1 QedK2`,
  `QedU2 QedL1`). Here every case gets the verdict of a process per module.
- **Run modules not connected by imports.** Each gets its own environment. Nothing one module
  declares reaches another unless it imports it, and then as its compiled module, as before.
- **Checks a process of its own made.** `finalizeImport` still refuses a module whose imports
  declare one name twice (case `QedR`). `quotInit` still follows the module's own imports, and
  lean4lean still refuses a module with none that does not declare the quotient (case `QedP0`). A
  module file that is missing or unreadable still fails the step.

No case was found in which the shared import gives a module another environment, so there is no
fallback to a process per module. What changes:

- **Memory.** A process keeps every file it read. A pair's solution imports its challenge modules,
  so the union of the closures is the solution's closure; a project's root module imports the rest.
  Two run modules with large disjoint closures would hold both.
- **A run module that another run module imports** is read twice, once to replay it and once as an
  import, the second time into memory. lean4lean frees no module data in this mode: the shared
  import keeps the import names of the module that named them, which live in that module's data.
- **Failures.** A file that cannot be imported ends the process at that module, and the step is
  rejected, as the loop rejected it. A cycle of imports, which only a forged header can make,
  overflows the stack in both. The loop could have reported an earlier module's rejection first;
  the step is now a fault. Neither accepts.

## Measurements

Native: a 2 vCPU VM, warm page cache. Under runsc: release-20261012.0, the toolchain and the modules
as read-only bind mounts, all processes of a step in one sandbox, as in a step pod. The VM's limit
of 20,000 open files does not fit `import Lean` under runsc, so the modules import `Lean.Meta`
(1,520 modules, 159,000 constants): five modules `QedB1` to `QedB5` with four declarations each, and
a solution that imports them. 1 module is `QedB1`; 3 are `QedB1`, `QedB2` and one importing both; 6
are `QedB1` to `QedB5` and one importing all. Before: the ADR 0022 builds, one process per module.
After: this build, one process. The median of three runs, wall time of the whole step; peak RSS of
the largest process.

| Where | Kernel | Modules | Before | After | Peak RSS before | Peak RSS after |
| --- | --- | --- | --- | --- | --- | --- |
| native | `qed-leanchecker` | 1 | 0.8 s | 0.8 s | 1,018 MiB | 1,015 MiB |
| native | `qed-leanchecker` | 3 | 2.3 s | 1.2 s | 1,018 MiB | 1,016 MiB |
| native | `qed-leanchecker` | 6 | 3.9 s | 2.2 s | 1,018 MiB | 1,016 MiB |
| native | `qed-lean4lean` | 1 | 0.8 s | 0.9 s | 890 MiB | 879 MiB |
| native | `qed-lean4lean` | 3 | 1.7 s | 1.2 s | 890 MiB | 879 MiB |
| native | `qed-lean4lean` | 6 | 4.4 s | 2.2 s | 890 MiB | 880 MiB |
| runsc | `qed-leanchecker` | 1 | 11.1 s | 7.8 s | 1,554 MiB | 1,551 MiB |
| runsc | `qed-leanchecker` | 3 | 27.6 s | 10.0 s | 1,554 MiB | 1,549 MiB |
| runsc | `qed-leanchecker` | 6 | 68.7 s | 18.6 s | 1,555 MiB | 1,549 MiB |
| runsc | `qed-lean4lean` | 1 | 9.4 s | 9.7 s | 1,543 MiB | 1,540 MiB |
| runsc | `qed-lean4lean` | 3 | 28.0 s | 12.6 s | 1,545 MiB | 1,542 MiB |
| runsc | `qed-lean4lean` | 6 | 75.5 s | 12.0 s | 1,545 MiB | 1,542 MiB |

With one module both builds do the same work; the differences there are noise from other jobs on the
VM, which spread the runsc runs by up to 70% (each run is in the pull request). Under runsc each
module after the first cost 8 to 13 s before and 0.5 to 2.2 s after.

## Consequences

- A counted kernel step in a library environment costs one import of the run's closure, a
  `finalizeImport` per module, and the replay of the run's own declarations. ADR 0021's limit of
  about 80 modules for a project within the 30-minute step goes with the per-module import.
- Peak memory stays that of the largest single import when one run module imports the others.
- The environment replay passes all roots to one process per kernel. Each root's modules are
  replayed one after another with one import, where upstream replayed them in tasks that read the
  closure again for each module.
- The core environment's `fresh` kernels run the same binaries with `--fresh`, whose path this
  change leaves as it was. Its attestations name the new binaries and `from`.
- The image build runs `same-verdicts.sh` twice, about 30 s each on 2 vCPU.
- Not verified: the step times in production with Formal Conjectures, under gVisor on a Lean node,
  and the memory of a run whose modules have large disjoint closures. Both need a Lean node and are
  measured from the attestations of the first batch after this change.
