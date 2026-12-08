/-
Held research reader for ordinary local Lean v4.33.1 outputs only.
Uses the actual import state and finalizer called by LeanChecker, and the existing
QedModules shared-import helper. It neither replays nor verifies any declaration.
-/
import QedModules
import Lean.Data.Json

open Lean QedModules

private def importJson (i : Import) : Json :=
  Json.mkObj [
    ("module", toJson i.module.toString),
    ("import_all", toJson i.importAll),
    ("is_exported", toJson i.isExported),
    ("is_meta", toJson i.isMeta)
  ]

private def importsJson (imports : Array Import) : IO Json := do
  if imports.size > 256 then
    throw <| IO.userError "too many direct import declarations for this research profile"
  for i in imports do
    if i.module.toString.utf8ByteSize > 512 then
      throw <| IO.userError "import name exceeds the research profile"
  return .arr (imports.map importJson)

private def regionJson (r : CompactedRegion) : Json :=
  Json.mkObj [("path", toJson r.filePath.toString), ("bytes", toJson r.size.toNat)]

private def phases (p : IRPhases) : String :=
  match p with
  | .runtime => "runtime"
  | .comptime => "comptime"
  | .all => "all"

/-- A selected ModuleData object may be shared between loaded region roots.
    Report every actual pointer-equal candidate; never infer one unique path.
    The state and finalized environment keep all these regions live until the
    measurement ends. ptrEq only compares live object addresses; none is dereferenced
    or emitted, and no region is freed during the process. -/
private unsafe def candidates (data : ModuleData)
    (all : Array (ModuleData × CompactedRegion)) : Array Nat := Id.run do
  let mut result := #[]
  for h : i in [:all.size] do
    if ptrEq data all[i].1 then
      result := result.push i
  return result

private def targetParts (target : Name) : IO (Array (ModuleData × CompactedRegion)) := do
  -- Same path lookup and ordinary complete olean chain as LeanChecker.replayFromImports.
  let main ← findOLean target
  unless (← main.pathExists) do
    throw <| IO.userError "target main object missing"
  let server := OLeanLevel.server.adjustFileName main
  let priv := OLeanLevel.private.adjustFileName main
  if (← server.pathExists) then
    unless (← priv.pathExists) do
      throw <| IO.userError "target private part missing"
    readModuleDataParts #[main, server, priv]
  else
    readModuleDataParts #[main]

private unsafe def measureView (mode : String) (shared : QedModules.Imports) (target : Name) : IO Json := do
  let fresh := mode == "fresh"
  let targetData ← if fresh then pure #[] else targetParts target
  let imports ← if fresh then
    pure #[{ module := target }]
  else
    let some (main, _) := targetData[0]? | throw <| IO.userError "target main data missing"
    pure main.imports
  let s ← if mode == "shared" then shared.state imports else do
    let (_, state) ← (importModulesCore imports).run
    pure state

  -- Per-module and shared LeanChecker both finalize the original dependency imports with
  -- isModule=true. Fresh imports the target as a non-module root (default private level).
  let env ← finalizeImport s imports {} 0 false false (isModule := !fresh)
  let map := (qed_private% Lean.Environment Lean.ImportState.moduleNameMap) s
  let names := (qed_private% Lean.Environment Lean.ImportState.moduleNames) s
  let main? := qed_private% Lean.Environment Lean.ImportedModule.mainModule?
  let parts := qed_private% Lean.Environment Lean.ImportedModule.parts
  let irParts := qed_private% Lean.Environment Lean.ImportedModule.irParts
  let irData? := qed_private% Lean.Environment Lean.ImportedModule.irData?
  let serverData? := qed_private% Lean.Environment Lean.ImportedModule.serverData?
  let needsIRTrans := qed_private% Lean.Environment Lean.ImportedModule.needsIRTrans
  unless names.size <= 2048 && env.header.modules.size == names.size &&
      env.header.moduleData.size == names.size && env.header.moduleNames == names &&
      env.header.regions.size <= 10240 do
    throw <| IO.userError "import state/finalized module order or research bound differs"
  let mut modules := #[]
  for i in [:names.size] do
    let some name := names[i]? | throw <| IO.userError "module name missing"
    let some mod := map[name]? | throw <| IO.userError "module state missing"
    let some eff := env.header.modules[i]? | throw <| IO.userError "effective import missing"
    let some data := env.header.moduleData[i]? | throw <| IO.userError "finalized data missing"
    unless eff.module == name && (main? mod).any (ptrEq data) do
      throw <| IO.userError "finalized view differs from selected import state"
    let o := parts mod
    let ir := irParts mod
    unless o.size <= 3 && ir.size <= 2 do
      throw <| IO.userError "unexpected loaded part count"
    let all := o ++ ir
    let some irData := irData? mod false | throw <| IO.userError "IR data missing"
    let serverData := (serverData? mod .private).getD data
    let declared ← importsJson data.imports
    modules := modules.push (Json.mkObj [
      ("module", toJson name.toString),
      ("import_all", toJson eff.importAll),
      ("is_exported", toJson eff.isExported),
      ("is_meta", toJson eff.isMeta),
      ("has_data", toJson eff.hasData),
      ("ir_phases", toJson (phases eff.irPhases)),
      ("needs_ir_trans", toJson (needsIRTrans mod)),
      ("data_is_module", toJson data.isModule),
      ("declared_imports", declared),
      ("oleans", .arr (o.map (regionJson ·.2))),
      ("ir_parts", .arr (ir.map (regionJson ·.2))),
      ("main_data_candidates", toJson (candidates data all)),
      ("ir_data_candidates", toJson (candidates irData all)),
      ("server_data_candidates", toJson (candidates serverData all))
    ])
  let direct ← importsJson imports
  let targetReplayPart : Option Nat := if fresh then none else some (targetData.size - 1)
  return Json.mkObj [
    ("mode", toJson mode),
    ("target", toJson target.toString),
    ("global_level", toJson ("private" : String)),
    ("load_ir_sig", toJson false),
    ("finalized_is_module", toJson env.header.isModule),
    ("trust_level", toJson env.header.trustLevel.toNat),
    ("direct_imports", direct),
    ("target_loaded_oleans", .arr (targetData.map (regionJson ·.2))),
    ("target_replay_part_index", toJson targetReplayPart),
    ("modules", .arr modules),
    ("finalized_regions", .arr (env.header.regions.map regionJson))
  ]

unsafe def main (args : List String) : IO UInt32 := do
  let fixture :: toolchain :: mode :: targets := args
    | throw <| IO.userError "expected fixture root, toolchain root, mode and target modules"
  unless (mode == "shared" && (1 <= targets.length && targets.length <= 3)) ||
      ((mode == "per-module" || mode == "fresh") && targets.length == 1) do
    throw <| IO.userError "unsupported view mode or target count"
  -- The reader itself is elaborated against the trusted installation and copied QedModules.
  -- Only after that do we replace resolution paths with these two explicit roots.
  searchPathRef.set [System.FilePath.mk fixture, System.FilePath.mk toolchain]
  let shared ← QedModules.Imports.new
  let mut views := #[]
  for target in targets do
    views := views.push (← measureView mode shared target.toName)
  IO.println (Json.arr views).compress
  return 0
