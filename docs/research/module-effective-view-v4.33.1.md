# Effective private import views in Lean 4.33.1

Status: held ordinary native research, 8 Dec 2026. This follows the module-part
inventory of ADR 0028's proposed registry work. It adds no check to verification,
and leaves all existing isolation, one-part, kernel and axiom checks unchanged.

## What is measured

The pinned Lean source in `src/lean/LeanChecker.lean` reads a target's olean
part chain, takes the main part's direct imports, calls
`importModulesCore` and `finalizeImport s imports {} 0 false false
(isModule := true)`, and replays the last target olean part. The current QED
shared-replay patch supplies the same finalizer with the state from
`QedModules.Imports.state`. The fresh checker imports the target itself under
Lean's ordinary private import level, then replays the environment.

The new research reader calls those actual import-state and finalizer APIs.
It does not execute the replay or call the actual checker executable. It copies
and compiles the existing `deploy/lean/replay/QedModules.lean` helper unchanged,
using the exact local Lean distribution. It measures three separate paths:

- Per-module: a fresh private import state for the target's actual recorded direct
  imports, with the usual finalizer, and the complete ordinary target olean chain.
  The selected replay target index is the last part, as the checker source selects.
- Shared: two targets in an explicit order, using the existing shared helper's
  actual state for each. Each state is then finalized in the same way.
- Fresh: actual `importModulesCore` on the target import itself and the corresponding
  private finalizer with `isModule = false`. The target is in the imported environment,
  rather than a separately loaded replay target.

All three use the private global level, trust level zero, and `loadIRSig = false`.
No fixture source is elaborated by the reader. The fixtures contain no initializers
or plugins, and the finalizer is called with `loadExts = false`. The reader does not
replay any declaration. This is an observation of the source-level import
and finalization calls on ordinary fixtures, not instrumentation of a production
checker Job's actual executable or a qualification of equivalent check modes.

## Snapshot and observation

The Python wrapper first copies the complete expected fixture module parts into a
private directory using the held native inventory's measured file-copy routine.
It then asks Lean to import the supplied full ordinary root against that fixture
snapshot and the explicit trusted toolchain module directory. In the resulting
actual `ImportState` and finalized environment, each `CompactedRegion.filePath`
and `size` names a loaded file. The wrapper copies only the toolchain files actually
reported by that root, measuring their SHA-256, original file mode and length.
It confirms the full root covers the entire supplied fixture part inventory.

The reader repeats the root import against only the two frozen snapshots.
The actual ordered region paths, sizes, flags, selected-data candidates and
module order must agree with the first observation after path normalization.
All further mode measurements use only these two explicit roots, set through
Lean's `searchPathRef` after the trusted reader has been elaborated. A file
missing from the frozen root, a path outside either root, an unexpected part
slot or a different finalized view refuses the report. No ambient search path
or live toolchain-file fallback is allowed during the measured modes.

For each actual `ImportState` module, in its actual order, the reader records:

- The finalized `EffectiveImport` flags, including `importAll`, `isExported`,
  `isMeta`, `hasData` and `irPhases`, plus the state's `needsIRTrans` flag.
- The selected main data's ordered import declarations and `isModule` flag.
- The actual olean and IR region groups, including path, byte length and the
  snapshot's SHA-256. The distinct group order is compared with the finalized
  environment's actual flat region array.
- Indices of the loaded data objects that match the actual finalized main data,
  the state's IR selection and the server data selection used by the finalizer.

The last item is deliberately a set of candidate indices, not a guessed part
name. The reader uses the same private-state accessor mechanism as the existing
shared helper to inspect the loaded data and calls the actual selection methods.
It compares the selected live `ModuleData` object against the loaded region-root
objects by pointer equality, while those objects remain live. No pointer address
is serialized. A selected object may be shared across several parts; a missing or
ambiguous match does not establish a unique physical path. This is a limit of
what this experiment can measure, rather than a reason to invent a file choice.

The JSON schema is `qed.research.module-import-view/v1`. Each view's research
digest binds its ordered declarations, actual resolved paths relative to the
fixture or toolchain root, exact bytes, effective flags, candidate indices,
mode, and digest of the measured reader/toolchain source and binary identities.
This is not the proposed production module-view or check identity. It is not
an attestation or proof of qualified effective-view coverage. Normalizing a
temporary snapshot root does not assert that arbitrary relocation is equivalent.

The tool is limited to already built, ordinary local trusted files. Neither the
native reader nor its pointer inspection is hostile-input containment. Fixture
names and discovery use the original inventory bounds. The snapshot is limited
to 512 MiB total and 32 MiB per part. The reader checks at most 2,048 effective
modules, 10,240 regions, 256 direct imports per module and 512-byte import names.
Each native process has a 2,048 MB Lean memory setting and a 60-second wall
timeout within the 240-second native-command scheduling budget. The budget
does not impose a hard deadline on synchronous copying, hashing or serialization.
Accepted output is capped at 16 MiB per native report and 32 MiB aggregate
after capture; this is not a streaming memory cap. The discovered closure is checked after importing
it; these limits do not make the native reader safe for adversarial files.

## Ordinary fixture observations

This research used the same exact Lean 4.33.1 native arm64 Darwin distribution,
release commit `819816b2e0a3bf405af45ae5c7af2491d8f5bee6`, and the same
dependency-free ordinary package as the prior module-part inventory. A temporary
copy repeats the ordinary public `Inventory.Visible` import in the split module
and adds a plain sibling `Inventory.OrdinaryMeta` which imports
`Inventory.MetaSupport` without the meta flag. The full root imports both
siblings. Lake builds the ordinary default and deferred compilation profiles
locally with `--no-cache`. The experimental deferred compiler is not proposed
for production here.

The default report copied 3,178 region files and 388,833,616 bytes. The deferred
report copied the same count of files and 388,837,288 bytes. Both full roots
recorded 638 effective modules. Each snapshot root import and its repeat against
only the frozen roots agreed on all normalized observed fields. The remaining
six default view records had these dimensions:

| Path and target | Effective modules | Loaded dependency/environment regions | Separate target olean parts |
| --- | ---: | ---: | ---: |
| Per-module Split | 634 | 3,170 | 3 |
| Shared Split | 634 | 3,170 | 3 |
| Per-module OrdinaryMeta | 632 | 3,160 | 1 |
| Shared OrdinaryMeta | 632 | 3,160 | 1 |
| Fresh Split | 635 | 3,175 | none, target included |
| Fresh OrdinaryMeta | 633 | 3,161 | none, target included |

One default wrapper run took 39.425 seconds for that snapshot and its actual
measurements. A later test run measured 65.018 seconds for default and 16.335
seconds for deferred. These individual, variable native measurements include
several reader processes, hundreds of MiB of snapshot copying, hashing and
large metadata output. They are not verification latency measurements or a
production implementation.

Both distinct implicit `Init` imports and the repeated identical
`Inventory.Visible` declaration were present in the actual ordered direct
imports. In particular, two public `Init` declarations had different
`isMeta` values. The effective import state listed each module only once.
The direct declaration list and effective ordered closure are separate evidence;
one cannot replace the other.

The Split target's complete olean load named main, server and private paths;
the per-module and shared path both selected target index two. The plain sibling
had only main, selected index zero. In both cases the fresh path included the
target in the ordinary imported environment, instead of a separate replay target.

For the split `Inventory.MetaSupport` dependency, the actual selected main data
matched its `.olean.private` region root, and the IR choice matched its full
`.ir` data. The native tests observed the same IR choice in both default and
deferred builds; the default `.ir.sig` was physically loaded as a 176-byte
placeholder and the deferred signature was populated and different. This private
mode did not select the placeholder in place of the full IR data. This does not
qualify the exported, server or `loadIRSig = true` compiler views.

The toolchain's actual `Init` selected main data object matched all three
loaded olean roots by pointer identity. The reader preserves all three candidate
indices. It therefore does not establish a unique selected file path for that
object by identity, even though the complete set of loaded bytes and the actual
selected data object are known.

### Shared state is observably different

The ordinary shared order was Split, then OrdinaryMeta. For both targets the
per-module and shared reports had equal actual ordered module names, loaded
region paths and bytes, target parts, selected-data candidates, direct imports
and finalizer settings.

For the first target, the measured flags and declarations also matched. For the
second, one module's flags differed:

| Module and field | Per-module | Shared |
| --- | --- | --- |
| Inventory.MetaSupport, is_meta | false | true |
| Inventory.MetaSupport, needs_ir_trans | false | true |

Both fields remained true in the shared cached state after the earlier meta
import. The same distinct difference was observed by the native tests with the
default and deferred compiler profiles. This measures the difference that the
shared helper's source documents. It does not establish that either counted
kernel ignores those flags in all relevant views. Equal paths, bytes and candidate
indices are insufficient to assert identical effective check identities or
equivalent replay coverage.

## Reproduction

```sh
QED_RESEARCH_LEAN_ROOT=/path/to/lean-4.33.1 \
  python3 -B scripts/bench/module-inventory/test_view.py
```

The test builds disposable ordinary package copies, measures all three paths,
independently hashes every observed fixture and toolchain region file from
the original trusted inputs, checks ordered import multiplicity versus effective
deduplication, and checks the actual private-choice observations and shared flag
difference. It also refuses an explicit root that does not cover the complete
expected fixture without emitting a partial report. The test is skipped without
an explicit local toolchain; ordinary Rust CI does not claim this native evidence.

To measure an already built ordinary local fixture with a root importing all
expected modules, invoke `view.py --lean-root … --lib-root … --root-module …
--target …` with one to three targets and the complete expected module set as
positional arguments. It emits one report on success; any refusal emits no
partial report.

## Still unqualified

This uses the pinned private-state and finalizer APIs, and the existing shared
helper, on native benign inputs. It does not measure the actual executable,
environment, effective argv or region set of a counted replay Job. No
`env.replay`, lean4lean check, exported view, server-specific view,
compiler `loadIRSig` view, arbitrary package resolver or gVisor delivery path
has been qualified by this experiment.

A separately reviewed checker instrumentation and acceptance path must bind
the actual loaded and selected bytes, any ambiguous choices, and every mode
and transitive flag needed by each counted kernel to the sealed check identity.
The genuine direct-declaration multiplicity and effective-state deduplication
must be represented separately. Shared versus per-module and fresh versus
relative replay cannot be merged merely because the mathematical goal or the
loaded bytes are the same. The current one-part rule for untrusted inputs and
the full existing verification path remain in force.
