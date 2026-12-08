# Private import observation in the verifier image

Status: held v4.33.1 ordinary-module prerequisite. The image build adds
separate pinned observer executables. No environment selects them, no verifier
step invokes them, and no existing check or attestation changes.

The observer follows the isolated import paths of pinned Lean commit
`819816b2e0a3bf405af45ae5c7af2491d8f5bee6`. The image builds it from
`deploy/lean/build-view-report.sh` without a third-party checkout and copies
its binary to `/opt/qed-export/v4.33.1/bin/qed-view-report`, beside the
existing read-only tools. The build checks the source pin and prints the
binary SHA-256. The executable also checks its built-in Lean commit.

## Invocation contract

A future trusted orchestrator can invoke one of:

```
qed-view-report --fresh QedRoot --root ABS --root ABS ...
qed-view-report --module A --root ABS --root ABS ...
```

The executable is intended to run only in the same network-denied verifier
sandbox as the pinned checkers, with sealed read-only input roots, immutable
toolchain and tool mounts, bounded process resources, a wall timeout and a
bounded output collector. It is not an independent sandbox. It imports before
it checks observed region identities; resource and mount isolation must hold
from before invocation through termination. No local source elaboration or
plugin load is requested. A report invocation performs no kernel replay.

The roots must be canonical absolute directories, disjoint, distinct and in
the exact order of the checker's `LEAN_PATH`. The environment must explicitly
set the same `LEAN_PATH` and `LEAN_SYSROOT`. One explicit root must be
`LEAN_SYSROOT/lib/lean`. The observer sets the search path to the exact list
plus that toolchain root again, as `initSearchPath` does. This prevents any
ambient root from being added. It records both the explicit roots and the
effective order. The caller must establish sealed contents, root ownership and
the existing module-root collision checks independently.

Fresh mode imports the actual synthetic `QedRoot` under the private level
with the import flag used by `withImportModules`. The finalized environment
has `isModule = false`. Module mode reads the actual ordinary target's
single olean region, uses its recorded direct imports, and finalizes the
environment with `isModule = true`. A nested directory bearing the target's
module prefix is refused because the actual module checker can expand that
target into several modules. Both modes use the actual isolated
`importModulesCore` and `Lean.Environment.finalizeImport`, trust level zero,
without loading extensions or preferring IR signatures. They do not use a
shared import state. The initial held target profile is ordinary private
modules in the run roots, including the synthetic root. Every such module
must have one olean, no split sidecar and an unambiguous selected data object.

This captures source-level import and finalization observations for the
Lean environment. It does not instrument a counted checker process, observe
the separate lean4lean kernel finalizer, establish equivalence of either
kernel's modes, prove completeness of replay or axiom coverage, or permit
reuse. Any future caller must bind the exact report command, source pin,
actual executable SHA-256, image, mounts, actual counted checker commands,
kernel profile and sealed inputs. Per-kernel mode coverage requires separate
qualification before any replay is omitted.

## Observation and hash handoff

On success the observer emits one JSON line of schema
`qed.module-import-observation/v2`. On refusal it exits nonzero without a
report. The fields include:

- The source pin, mode, target, explicit roots and toolchain root index,
  effective search-order indices, private level, isolated import-state
  implementation, Lean finalizer, trust level, IR-signature setting, and
  finalized `isModule`.
- Ordered direct import declarations with their three actual flags.
  Duplicates are kept. Per-module mode also identifies the actual loaded
  target part, replay index zero and its ordered declaration names.
- Every effective module in the finalized order, including all effective
  import flags, data/IR state and the selected data's ordered import
  declarations.
- Each module's ordered olean and IR region groups. Their flattened order
  (all olean groups, then all IR groups) must equal the actual finalized
  region inventory. Each region reports the explicit root index, exact slot
  path relative to it, part kind and byte length. The actual region path and
  size must agree with the expected canonical regular file. No pointer
  address is emitted.
- For main, IR and server data selection, all matching live object indices
  in the combined olean-plus-IR group. Toolchain modules can have several
  matching indices; the report marks this explicitly. The candidates are
  observations of pointer equality and cannot identify a unique file when
  the data is shared. A missing candidate is refused.
- For each ordinary run module, all actual `ModuleData.constNames` in order,
  including auxiliary or private names, checked against the constants'
  own names one to one with no duplicates. Toolchain declaration names
  are not repeated. The synthetic root must declare nothing.
- The mandatory `ordinary_names_disjoint` and
  `ordinary_selected_constants_match` fields are true only after the
  additional actual selected-declaration inventory checks below.

The v2 observer retains the actual finalized `Kernel.Environment`. For
Lean's finalizer this is `env.toKernelEnv`, the same kernel map backing
`env.constants.map₁` used by both pinned fresh replays. For the independent
module finalizer it is the actual returned kernel environment.

All ordinary `ModuleData` declaration names must be mutually disjoint
across every imported ordinary module and the separate standalone target.
The observer checks both actual Lean names and their emitted strings. It
scans the actual selected toolchain declaration arrays without emitting their
names. An ordinary name may not overlap any selected toolchain declaration
or the actual selected toolchain module-index metadata. This scan permits
at most 1,000,000 selected toolchain declaration and extra-name entries.
All ordinary declared constants must be neither unsafe nor partial, because
both counted replay implementations skip those categories.

For each ordinary imported declaration, the actual finalized map₁ entry and
kernel lookup must be the exact same live `ConstantInfo` object as that
module's own actual constant in its selected `ModuleData`; its actual
`const2ModIdx` entry must identify that same module row. The local map
must not contain another entry for that name. This is a pointer identity
check on live objects, not structural or semantic equivalence. No pointers
are emitted. If a standalone ordinary target is separately loaded for later
replay, each of its names must be absent from the actual finalized import
constant and module-index maps. The separate target is not yet in a kernel
environment and is not described as replayed. These checks refuse an
ordinary declaration inventory that cannot be assigned to its own exact
selected constant, even if two modules declare the same name and both
declarations are valid.

The observer reports actual resolved part identity and byte length; it does
not hash bytes itself. This is an explicit trusted-side hash handoff. The
caller must independently hash each exact reported canonical regular file,
including the separate module target and every toolchain candidate/region,
under the same immutable mounts and compare lengths. Merely hashing the JSON,
substituting a module name for a file or hashing one candidate is
insufficient. A report that lacks a needed region, has an unexpected root,
has conflicting declaration inventories or cannot be independently hashed
cannot supply coverage. The observer does not replace `qed-modcheck`, the
export, comparator, axiom checks, kernel exit evidence, or signed-log evidence.

The accepted profile caps explicit roots at eight, effective modules at
2,048, observed regions including the separate target at 10,240, each region
at 32 MiB, aggregate region bytes at 512 MiB, each direct import list at 256,
module names at 512 UTF-8 bytes, aggregate run declaration names at 8,192,
each run declaration name at 2,048 bytes and accepted serialized JSON at
16 MiB. These are observation/acceptance bounds, not hard allocation caps
on Lean's import machinery. They do not establish hostile-input containment.

## Native developer check

```sh
QED_RESEARCH_LEAN_ROOT=/absolute/pinned/lean-4.33.1 \
  python3 -B scripts/bench/view-report/test_view_report.py
```

This builds the executable with the same script used by the image, compiles
ordinary A and B fixtures using the exact native Lean, and writes the fresh
root using the unchanged module checker. It observes the actual fresh and
isolated module import views, duplicate import declarations, declaration
inventories (including a private theorem), split toolchain candidates and
independent file lengths and hashes. It also checks refusal of unsupported invocations and an ordinary pair
that independently declares the same benign theorem name twice. This is a native
developer check, not a qualification of the future sandbox or a production
latency measurement.

In a native arm64 Darwin fixture with A importing Init and B importing A
twice, the per-module A, per-module B and fresh root observations covered
631, 632 and 634 effective modules respectively. They reported 3,155,
3,156 and 3,158 finalized regions, about 389 MB of files and 1.1 MB of JSON
each. This fixture exhibited multiple main/server pointer candidates for
Init. The ordinary run modules each had one part and one candidate per
selection. These are native observations only.

## Independent kernel import observation

The image also builds `/opt/lean4lean/v4.33.1/bin/qed-lean4lean-view-report`
inside the existing verifier kernel's pinned source checkout
`61ff34ddcc852e9cec61a73f3e688b6b2011b78e`. Its separate build script
checks the Lean and Lean4Lean source pins and the unchanged tracked kernel
sources and dependency manifest before the build. Like the first observer,
it is not selected by an environment and no verifier step invokes it.

The source paths differ in the two modes. The pinned
`Lean4Lean.Replay.replayFromFresh` invokes
`Lean.withImportModules #[module] {} (trustLevel := 0)` and takes
`env.constants.map₁` as the declarations for replay into its independent
empty kernel environment. That import path uses the same Lean finalizer
as the first fresh observer. The observer records the fresh import state,
not the independent kernel's new replay environment or its replay result.

The pinned `Lean4Lean.Replay.replayFromImports` reads the last actual target
olean part, invokes `importModulesCore` with that part's imports, and calls
`Lean.Kernel.Environment.finalizeImport s mod.imports module 0` as defined
in `Lean4Lean/Environment/Basic.lean`. Under the held ordinary one-part
profile, both target readers take the same sole target part. The independent
observer invokes this actual foreign finalizer. It checks the resulting
header's ordered imports, modules, selected data and loaded region paths.
It does not substitute Lean's environment finalizer or a copied
implementation.

The independent observer takes the same CLI and emits
`qed.lean4lean-module-import-observation/v2`. Its schema has the same fields
and bounds as the Lean import observation, with two additional fields:

- `lean4lean_commit` is the pinned source commit above.
- `finalized_main_module` is the actual header's main module, null for the
  fresh import, the exact target for the independent module finalizer.

In fresh mode the finalizer field is
`Lean.Environment.finalizeImport`; the remaining common fields follow the
Lean fresh observation. In module mode the finalizer field is
`Lean.Kernel.Environment.finalizeImport`. This finalizer sets
`finalized_is_module=false`, selects each module's private data via
`getData? mod .private`, and retains only the ordered olean part regions in
its environment header. The module rows still report every IR region that
the actual import state read, and the trusted hash handoff must cover those
too. `finalized_regions` contains only the flattened olean groups in module
mode. The actual independent kernel finalizer does not select IR or server
data; `ir_data_candidates` and `server_data_candidates` are null in that
mode, not inferred empty arrays or fabricated choices. The ambiguity flag
covers all the candidate arrays that apply. Ordered target declarations and
ordinary run names still come from the actual data objects.

The source also differs in how its constant-to-module map is made: the
independent finalizer uses each selected module data's `extraConstNames`;
Lean's finalizer uses the selected IR data's extra names. These names are
code-generator metadata outside the actual kernel declaration array, and
neither observer treats them as replayed declarations. The exact file
hashes still cover their bytes. Similar observed import views do not prove
equal final kernel environments, replay coverage, outcome equivalence, or
permission to omit a check.

The native developer check builds the actual independent observer from a
copy of an exact checkout, with the pinned dependency lock, and calls both
actual finalizers on the same ordinary fixture:

```sh
QED_RESEARCH_LEAN_ROOT=/absolute/pinned/lean-4.33.1 \
QED_RESEARCH_LEAN4LEAN_SOURCE=/absolute/lean4lean-at-pin \
  python3 -B scripts/bench/view-report/test_lean4lean_view_report.py
```

On the same native fixture described above, the independent module
finalizer recorded 1,893 olean regions for A and 1,894 for B. It had the
same ordered import-state module rows as the Lean module observation
except for the non-applicable IR and server candidate fields. The fresh
observer had the same 634 modules and 3,158 regions as the Lean fresh
observation. Each observation still needs its own exact tool hash,
sandbox and counted checker invocation identity. No checker-process
instrumentation, hosted qualification or production activation has
happened here.
