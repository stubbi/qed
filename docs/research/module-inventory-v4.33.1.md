# Native module inventory for Lean 4.33.1

Status: held local research, 8 Dec 2026. Supports the inventory questions in proposed
ADR 0028 and ADR 0031. Nothing runs this tool in verification, ingestion, delivery or admission.
The current one-part rule for untrusted runs and the existing module checks are unchanged.

## Method

Use only an already built, ordinary local fixture from a trusted source. The native Lean
module reader is not a sandbox. Never give this tool an uploaded package, an adversarial
compiled object or files an untrusted process can still change.

`scripts/bench/module-inventory/inventory.py` takes an explicit library root, the complete
expected module names in that root and a trusted Lean 4.33.1 installation. It checks the
reported Lean commit and matching Lake version. It records the binary hashes and hashes of
the toolchain source APIs used here. This is a partial toolchain identity, not the sealed
toolchain manifest required for admission.

The Python side checks the expected relative module paths and file set without using an
ambient Lean search path. The supported shape is one `.olean`, or the complete set
`.olean`, `.olean.server`, `.olean.private`, `.ir.sig`, `.ir`. It copies and hashes
each regular file in a private snapshot. It records the original relative path, mode,
length and SHA-256, checking that the source file did not change during the read. Existing
Lake hash sidecars are recorded separately with their exact 16-byte lowercase hexadecimal
value, length and SHA-256. A missing sidecar is reported as absent. An orphan sidecar, a
missing part, an unexpected module-related file or a disagreeing hash refuses the inventory.

The copied trusted `ModuleInventory.lean` reads the snapshot using
`Lean.readModuleDataParts`, first the three olean files in their writer's order,
then the two IR files as a separate chain. A one-part module reads only its main file.
The observed main `ModuleData.isModule` must agree with the physical file set. All
meaningful part headers must agree on that flag and the exact ordered `Array Import`.
The reader records the actual `module`, `importAll`, `isExported` and `isMeta` fields,
using snake-case JSON keys. It independently computes each file's Lake binary hash using
`Lake.computeBinFileHash` and `Hash.hex`. The 64-bit Lake hash is metadata for Lake's
incremental build; SHA-256 is the separate content identity.

The module name in this report is the expected path name. The `ModuleData` structure
does not itself assert that path's package identity. The report does not inventory
`.ilean`, traces, native artifacts, source files or other package outputs. A complete
part inventory for the expected modules is only one input to the future package manifest.
It does not establish the complete package manifest, dependencies or entitlement.

The local tool bounds the expected names to 24 modules, the directory walk to 4,096
entries and depth 16, each part to 32 MiB, the copied total to 128 MiB and each header
to 256 direct imports of at most 512 UTF-8 bytes per name. It checks emitted JSON against
a 1 MiB limit and invokes a separate Lean process for each module with a 1,024 MB Lean
memory limit and a 30-second timeout within a 120-second reader budget. The reader process
uses a private directory and explicit toolchain binaries, without a candidate package
import path or its Lake configuration. Original build files remain unchanged. These
limits are for ordinary local research, not hostile-file containment.

## Measured ordinary fixture

The included fixture is a dependency-free Lean package with six modules. Two omit the
module header; four use it. Its split module uses public, import-all and meta import declarations, with private
export modes. Neither the fixture nor the research tool needs Mathlib.

Tests used the supplied native distribution:

- Lean 4.33.1, arm64-apple-darwin24.6.0, release commit
  `819816b2e0a3bf405af45ae5c7af2491d8f5bee6`.
- Lean executable SHA-256:
  `1b370cfcbf44e80d1b004ab1b1ab9a4c73951f9f7c242140bcff9bc577576554`.
- Lake 5.0.0-src+819816b; executable SHA-256:
  `58261a1a2fa1a362376c71e02ca854a093e71cc5e6ea64b287a931cb2565273d`.

Two separate local `lake --no-cache build` runs produced these observations. The
second fixture copy sets the experimental `compiler.postponeCompile = true` option
in its local Lake configuration. This measures the output layouts; it is not a
proposal to use that option for production.

| Observation | Default compilation | Deferred compilation |
| --- | ---: | ---: |
| Modules | 6 | 6 |
| Plain modules | 2 | 2 |
| Module-system modules | 4 | 4 |
| Module part files | 22 | 22 |
| Module part bytes | 37,000 | 40,672 |
| Lake hash sidecars matching computed hashes | 22/22 | 22/22 |
| Default IR-signature placeholders | 4 | 0 |
| Build wall time, seconds | 3.913 | 2.530 |
| Research inventory wall time, seconds | 4.833 | 4.032 |

These are two individual native measurements, not estimates of verifier performance,
Linux performance, replay coverage or latency at package-registry scale. The inventory
time includes starting Lean separately for each module.

### IR signature headers

In the default build, each of the four `.ir.sig` parts was 176 bytes. Lean's
`writeModule` in the pinned `src/lean/Lean/Environment.lean` writes a default
`ModuleData` at that path when writing IR. The reader recognized that exact logical
placeholder: `isModule = false`, empty imports, empty constant arrays, empty extra
constant names and empty entries. This is not a matching module header. It is reported
as `default_ir_sig_placeholder` rather than inventing an import declaration or
treating the module as plain. The other four headers of each split module matched.

The deferred compilation invokes `leanir`, whose pinned `src/lean/LeanIR.lean`
writes `mkIRSigData` and the full IR data as two parts. The four signatures were
1,696 to 3,272 bytes, and all five headers of each split module matched.
The local tests distinguish these two cases. The default placeholder is allowed
only in the IR-signature slot and only when its complete logical data is empty.

### Ordered import declarations

The following are the actual header declarations of `Inventory.Split`, in order,
in both profiles. They come from the loaded main `ModuleData`, not a source parser.

| Module | import_all | is_exported | is_meta |
| --- | --- | --- | --- |
| Init | false | true | false |
| Init | false | true | true |
| Inventory.Visible | false | true | false |
| Inventory.Internal | true | false | false |
| Inventory.MetaSupport | false | false | true |

The ordinary `Inventory.Plain` header also records the two ordered `Init` entries,
then `Inventory.Visible` and `Inventory.Split`, both ordinary public non-meta imports.
The two implicit `Init` declarations are distinct in their mode. A later graph
resolver must retain the ordered declarations and flags; deduplicating by module
name would lose information.

A third local build repeated the same explicit `import Inventory.Visible` in the
plain module and the same `public import Inventory.Visible` in the split module.
Lean built both ordinary source files successfully. Both loaded headers retained
two adjacent identical entries for that module, with all three flags equal.
Even repeated declarations of the same name and mode must remain in order.
This is a separate ordinary fixture observation, not an additional timed row
above.

## Reproduction

Run the native tests with the exact local distribution:

```sh
QED_RESEARCH_LEAN_ROOT=/path/to/lean-4.33.1 \
  python3 -B scripts/bench/module-inventory/test_inventory.py
```

They build the default, deferred and repeated-import ordinary fixtures in temporary
directories without downloaded Lake caches, check the actual part headers,
repeated import declarations, SHA-256 and Lake sidecar evidence,
refuse missing individual parts and all missing split extras, refuse a missing
or unlisted module in the expected set, and report an independently computed
Lake hash when its sidecar is missing. No test constructs or inspects a malformed
compiled object. Test execution without the explicit local toolchain is skipped,
so the ordinary Rust CI does not claim to have run these native checks.

For a frozen copy of the same fixture after its ordinary Lake build:

```sh
python3 -B scripts/bench/module-inventory/inventory.py \
  --lean-root /path/to/lean-4.33.1 \
  --lib-root /path/to/fixture/.lake/build/lib/lean \
  Inventory Inventory.Internal Inventory.MetaSupport Inventory.Plain \
  Inventory.Split Inventory.Visible
```

The command emits one `qed.research.module-inventory/v1` JSON object on success.
A refusal emits no partial inventory.

## Still unqualified

The loaded direct import declarations are not an effective imported environment.
The pinned Lean source's `EffectiveImport` and `importModulesCore` distinguish
loaded data, IR phases and transitively resolved mode; these depend on the
root, global import level and the resolved closure. This reader does not call
`importModules` for the fixture, determine its effective graph or infer the
exact part set used by an importer, elaborator, server or kernel. Equal part
headers alone say nothing about kernel replay coverage.

Before accepting split modules into registry verification, a separately reviewed
isolated check must establish the complete effective view and the exact bytes
seen by each counted kernel in each supported profile. This finding does not
authorize switching off any existing one-part, module-identity, replay or axiom
check, and it is not evidence of a proof verdict. Actual artifact delivery,
full toolchain and package identities, admission, immutable publication and
external resolver use remain separate milestones.
