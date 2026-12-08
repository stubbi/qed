/- Held private view observation for the exact Lean 4.33.1 pin.
   This tool is a separate pinned verifier step, not a kernel or admission verdict.
   The caller must supply only exact read-only sealed roots, sandbox the reader,
   independently hash its observed files, and bind the actual checker invocation.
-/
import QedModules
import Lean.Data.Json

open Lean QedModules System

namespace QedViewObservation

private def pin : String := "819816b2e0a3bf405af45ae5c7af2491d8f5bee6"
private def maxRoots : Nat := 8
private def maxModules : Nat := 2048
private def maxRegions : Nat := 10240
private def maxPartBytes : Nat := 32 * 1024 * 1024
private def maxRegionBytes : Nat := 512 * 1024 * 1024
private def maxReportBytes : Nat := 16 * 1024 * 1024
private def maxRunNames : Nat := 8192
-- A bounded scan of the actual selected toolchain declaration arrays. No
-- toolchain declaration names or pointers are included in the report.
private def maxToolchainNames : Nat := 1000000

private def refuse (message : String) : IO α :=
  throw <| IO.userError message

-- The initial pilot accepts only ordinary portable module components. The reported
-- part paths are constructed from the actual Name, never from a display-only path.
private def portableComponent (s : String) : Bool :=
  !s.isEmpty && s.utf8ByteSize <= 128 && s.toList.all fun c =>
    let n := c.toNat
    (65 <= n && n <= 90) || (97 <= n && n <= 122) || (48 <= n && n <= 57) || c == '_'

private def moduleParts : Name → Option (List String)
  | .anonymous => some []
  | .num .. => none
  | .str p s => if portableComponent s then (moduleParts p).map (· ++ [s]) else none

private def moduleString (name : Name) : IO String := do
  let some parts := moduleParts name | refuse "unsupported module name in private-view report"
  let text := String.intercalate "." parts
  unless !parts.isEmpty && text.utf8ByteSize <= 512 && text.toName == name do
    refuse "module name is outside the private-view profile"
  return text

private def importJson (i : Import) : IO Json := do
  return Json.mkObj [
    ("module", toJson (← moduleString i.module)),
    ("import_all", toJson i.importAll),
    ("is_exported", toJson i.isExported),
    ("is_meta", toJson i.isMeta)
  ]

private def importsJson (imports : Array Import) : IO Json := do
  unless imports.size <= 256 do refuse "too many direct import declarations"
  return .arr (← imports.mapM importJson)

private def canonicalDirectory (text : String) : IO FilePath := do
  let path := FilePath.mk text
  unless path.isAbsolute && text.utf8ByteSize <= 1024 && !text.contains ':' &&
      !text.toList.any (fun c => c.toNat < 32 || c.toNat == 127) do
    refuse "search root must be a bounded absolute path"
  unless (← IO.FS.realPath path) == path &&
      (← path.symlinkMetadata).type == .dir && text != "/" do
    refuse "search root must be a canonical real directory"
  return path

private def rootArguments : List String → IO (List String)
  | [] => pure []
  | "--root" :: path :: rest => do
    return path :: (← rootArguments rest)
  | _ => refuse "expected repeated --root ABS arguments"

private structure PathContext where
  roots : Array FilePath
  toolchain : Nat

private def checkedRoots (args : List String) : IO PathContext := do
  unless args.length <= maxRoots * 2 do refuse "too many root arguments"
  let roots ← rootArguments args
  unless 1 <= roots.length && roots.length <= maxRoots do
    refuse "unsupported search root count"
  -- Context::lean_env supplies these values. Do not accept a different ambient
  -- LEAN_PATH or use findSysroot's executable-search fallback.
  unless (← IO.getEnv "LEAN_PATH") == some (String.intercalate ":" roots) do
    refuse "explicit roots must exactly match LEAN_PATH"
  let some sysroot ← IO.getEnv "LEAN_SYSROOT" | refuse "explicit LEAN_SYSROOT is required"
  let tc ← canonicalDirectory ((FilePath.mk sysroot / "lib" / "lean").toString)
  let roots ← roots.toArray.mapM canonicalDirectory
  for h : i in [:roots.size] do
    for j in [i+1:roots.size] do
      let a := roots[i].toString
      let b := roots[j]!.toString
      unless a != b && !(a ++ "/").isPrefixOf b && !(b ++ "/").isPrefixOf a do
        refuse "duplicate or overlapping search roots"
  let some tcIndex := roots.findIdx? (· == tc) | refuse "explicit roots must include the toolchain lib/lean"
  -- This is LeanChecker's exact order: LEAN_PATH followed by the same built-in
  -- directory once more. The appended root is not a fallback outside the list.
  searchPathRef.set (roots.toList ++ [tc])
  return ⟨roots, tcIndex⟩

private def phases (p : IRPhases) : String :=
  match p with
  | .runtime => "runtime"
  | .comptime => "comptime"
  | .all => "all"

-- A selected data object can share region roots. Keep all matching indices.
-- The ImportState and environment retain these live objects for this process;
-- pointer equality compares addresses only. No address is dereferenced or emitted.
private unsafe def candidates (data : ModuleData)
    (all : Array (ModuleData × CompactedRegion)) : Array Nat := Id.run do
  let mut result := #[]
  for h : i in [:all.size] do
    if ptrEq data all[i].1 then
      result := result.push i
  return result

private structure ObservedRegion where
  rootIndex : Nat
  path : String
  part : String
  bytes : Nat
  deriving BEq, Inhabited

private def regionJson (r : ObservedRegion) : Json :=
  Json.mkObj [
    ("root_index", toJson r.rootIndex),
    ("path", toJson r.path),
    ("part", toJson r.part),
    ("bytes", toJson r.bytes)
  ]

private def observeRegion (ctx : PathContext) (name : Name) (part : String)
    (region : CompactedRegion) : IO ObservedRegion := do
  let text ← moduleString name
  let some components := moduleParts name | refuse "invalid module path"
  let relative := String.intercalate "/" components ++ "." ++ part
  let size := region.size.toNat
  unless 0 < size && size <= maxPartBytes do refuse "observed region exceeds the part bound"
  let some i := ctx.roots.findIdx? fun root =>
    root / relative == region.filePath
    | refuse s!"observed {text} part is outside its exact declared root/slot"
  let path := ctx.roots[i]! / relative
  -- The actual Lean import happened inside the caller's sandbox. This post-read
  -- identity check rejects aliases or unexpected region paths; it is not a
  -- standalone path-opening sandbox for arbitrary compiled input.
  unless (← IO.FS.realPath path) == path do
    refuse "observed file is not its canonical expected path"
  let metadata ← path.symlinkMetadata
  unless metadata.type == .file && metadata.byteSize.toNat == size do
    refuse "observed region differs from the exact regular file length"
  return ⟨i, relative, part, size⟩

private def observeGroup (ctx : PathContext) (name : Name) (roles : Array String)
    (parts : Array (ModuleData × CompactedRegion)) : IO (Array ObservedRegion) := do
  unless parts.size <= roles.size do refuse "unexpected observed part count"
  let mut result := #[]
  for h : i in [:parts.size] do
    result := result.push (← observeRegion ctx name roles[i]! parts[i].2)
  return result

private def oleanRoles : Array String := #["olean", "olean.server", "olean.private"]
private def irRoles : Array String := #["ir.sig", "ir"]

private def existsWithoutFollowing (file : FilePath) : IO Bool := do
  try
    let _ ← file.symlinkMetadata
    pure true
  catch
    | .noFileOrDirectory .. => pure false
    | e => throw e

private def checkedNames (data : ModuleData) : IO (Array String) := do
  unless !data.isModule && data.constNames.size == data.constants.size &&
      data.constNames.size <= maxRunNames do
    refuse "ordinary run module declaration inventory is incomplete or exceeds its bound"
  let mut seen : NameHashSet := {}
  let mut seenText : Std.HashSet String := {}
  let mut names := #[]
  for h : i in [:data.constNames.size] do
    let n := data.constNames[i]
    let c := data.constants[i]!
    unless n == c.name && !seen.contains n do
      refuse "ordinary run module names and constants disagree"
    -- Both counted replay implementations skip unsafe and partial constants.
    -- Refuse them here so this inventory contains only eligible declarations.
    unless !c.isUnsafe && !c.isPartial do
      refuse "ordinary run declaration is outside the counted replay inventory"
    seen := seen.insert n
    let text := n.toString
    unless !text.isEmpty && text.utf8ByteSize <= 2048 && !seenText.contains text do
      refuse "ordinary run declaration name is ambiguous or exceeds the profile"
    seenText := seenText.insert text
    names := names.push text
  return names

private def ordinaryRunPart (ctx : PathContext) (name : Name)
    (parts : Array ObservedRegion) (ir : Array ObservedRegion) (data : ModuleData) : IO (Array String) := do
  unless parts.size == 1 && parts[0]!.rootIndex != ctx.toolchain && ir.isEmpty && !data.isModule do
    refuse "ordinary run view requires exactly one compiled part"
  let path := ctx.roots[parts[0]!.rootIndex]! / parts[0]!.path
  let some components := moduleParts name | refuse "invalid module name"
  let base := ctx.roots[parts[0]!.rootIndex]! / String.intercalate "/" components
  -- Reject even unselected split parts belonging to an observed run module.
  for suffix in ["olean.server", "olean.private", "ir.sig", "ir"] do
    if (← existsWithoutFollowing (base.addExtension suffix)) then
      refuse "unexpected additional part in ordinary run root"
  unless path == base.addExtension "olean" do refuse "ordinary run part mismatch"
  checkedNames data

private def targetParts (ctx : PathContext) (name : Name) :
    IO (Array ObservedRegion × Array (ModuleData × CompactedRegion)) := do
  -- Kernel CLI treats a module as a prefix in module mode. The pilot allows
  -- exactly one target; refuse any nested directory instead of enumerating it.
  let some components := moduleParts name | refuse "invalid target path"
  let relative := String.intercalate "/" components
  for root in ctx.roots do
    if (← (root / relative).isDir) then
      refuse "module target may expand to multiple kernel replay targets"
  let main ← findOLean name
  unless (← main.pathExists) do refuse "target object missing"
  let parts ← readModuleDataParts #[main]
  unless parts.size == 1 do refuse "unexpected target region count"
  let some (data, r) := parts[0]? | refuse "target object data missing"
  let measured ← observeRegion ctx name "olean" r
  let _ ← ordinaryRunPart ctx name #[measured] #[] data
  return (#[measured], parts)

private def reportBudget (value : Json) (used : Nat) : IO Nat := do
  let total := used + value.compress.utf8ByteSize
  unless total <= maxReportBytes do refuse "private-view report exceeds the output bound"
  return total

-- An independent binary supplies the exact pinned foreign finalizer. Fresh
-- mode uses Lean's own import path for both pinned checker sources.
structure ForeignFinalizer where
  commit : String
  finalize : ImportState → Array Import → Name → IO Kernel.Environment

private def readView (imports : Array Import) (target : Name) (fresh : Bool)
    (foreign : Option ForeignFinalizer) : IO (ImportState × Kernel.Environment) := do
  let read := do
    let (_, s) ← (importModulesCore imports).run
    let env ← if fresh then
      (·.toKernelEnv) <$> Lean.finalizeImport s imports {} 0 false false
    else match foreign with
      | some f => f.finalize s imports target
      | none => (·.toKernelEnv) <$> Lean.finalizeImport s imports {} 0 false false (isModule := true)
    pure (s, env)
  -- withImportModules uses importModules, which wraps its body in this flag.
  -- The isolated per-module checker directly calls the two operations instead.
  if fresh then withImporting read else read

-- This declaration permits the live-object pointer comparison above. No
-- region is freed before the report is complete; imported data must remain
-- within the caller's existing process isolation.
private unsafe def measureView (ctx : PathContext) (mode : String) (target : Name)
    (foreign : Option ForeignFinalizer) : IO Json := do
  let fresh := mode == "fresh"
  let usesLeanFinalizer := fresh || foreign.isNone
  let (targetParts, targetData) ←
    if fresh then pure (#[], #[]) else targetParts ctx target
  let imports ← if fresh then pure #[{ module := target }] else do
    let some (data, _) := targetData[0]? | refuse "target data missing"
    pure data.imports
  let (s, env) ← readView imports target fresh foreign
  let header := env.header
  let map := (qed_private% Lean.Environment Lean.ImportState.moduleNameMap) s
  let names := (qed_private% Lean.Environment Lean.ImportState.moduleNames) s
  let main? := qed_private% Lean.Environment Lean.ImportedModule.mainModule?
  let getData? := qed_private% Lean.Environment Lean.ImportedModule.getData?
  let parts := qed_private% Lean.Environment Lean.ImportedModule.parts
  let irParts := qed_private% Lean.Environment Lean.ImportedModule.irParts
  let irData? := qed_private% Lean.Environment Lean.ImportedModule.irData?
  let serverData? := qed_private% Lean.Environment Lean.ImportedModule.serverData?
  let needsIRTrans := qed_private% Lean.Environment Lean.ImportedModule.needsIRTrans
  unless names.size <= maxModules && header.modules.size == names.size &&
      header.moduleData.size == names.size && header.moduleNames == names &&
      header.regions.size <= maxRegions && header.isModule == (!fresh && usesLeanFinalizer) &&
      header.trustLevel == 0 && header.imports == imports &&
      header.mainModule == (if usesLeanFinalizer then .anonymous else target) do
    refuse "unexpected finalized module order or research bound"
  let mut modules := #[]
  let mut seenNames : NameHashSet := {}
  let mut seenRegions : Std.HashSet (Nat × String) := {}
  let mut observedOleans : Array ObservedRegion := #[]
  let mut observedIr : Array ObservedRegion := #[]
  let mut actualOleans : Array CompactedRegion := #[]
  let mut actualIr : Array CompactedRegion := #[]
  let mut reportBytes := 0
  let mut regionBytes := targetParts.foldl (fun acc r => acc + r.bytes) 0
  let mut runNames := 0
  -- Ordinary names remain unique over imported data and the standalone
  -- target. Collect actual Names, not just their display strings.
  let mut ordinaryNames : NameHashSet := {}
  let mut ordinaryPrinted : Std.HashSet String := {}
  let mut toolchainRows : Array Nat := #[]
  let mut ambiguous := false
  let mut foundTarget := false
  for h : i in [:names.size] do
    let name := names[i]
    if seenNames.contains name then refuse "duplicate effective module name"
    seenNames := seenNames.insert name
    let some mod := map[name]? | refuse "module state missing"
    let some eff := header.modules[i]? | refuse "effective import missing"
    let some data := header.moduleData[i]? | refuse "finalized data missing"
    let selected := if usesLeanFinalizer then main? mod else getData? mod .private
    unless eff.module == name && selected.any (ptrEq data) do
      refuse "finalized view differs from selected import state"
    let o := parts mod
    let ir := irParts mod
    let observedO ← observeGroup ctx name oleanRoles o
    let observedI ← observeGroup ctx name irRoles ir
    let all := o ++ ir
    let observed := observedO ++ observedI
    let some first := observed[0]? | refuse "module has no loaded region"
    unless observed.all (·.rootIndex == first.rootIndex) do
      refuse "module regions do not belong to one explicit root"
    for r in observed do
      if seenRegions.contains (r.rootIndex, r.path) then refuse "duplicate observed region"
      seenRegions := seenRegions.insert (r.rootIndex, r.path)
      regionBytes := regionBytes + r.bytes
      unless regionBytes <= maxRegionBytes && seenRegions.size + targetParts.size <= maxRegions do
        refuse "private-view region inventory exceeds its bound"
    let mainChoices := candidates data all
    unless !mainChoices.isEmpty do refuse "main data is missing from observed region choices"
    let (irChoices, serverChoices) ← if usesLeanFinalizer then do
      let some irData := irData? mod false | refuse "IR data missing"
      let serverData := (serverData? mod .private).getD data
      let a := candidates irData all
      let b := candidates serverData all
      unless !a.isEmpty && !b.isEmpty do
        refuse "loaded IR/server data is missing from observed region choices"
      pure (some a, some b)
    else
      -- Kernel.Environment.finalizeImport has no IR or server selection.
      pure (none, none)
    if mainChoices.size != 1 || irChoices.any (·.size != 1) ||
        serverChoices.any (·.size != 1) then
      ambiguous := true
    let declaredNames ← if first.rootIndex == ctx.toolchain then do
      toolchainRows := toolchainRows.push i
      pure Json.null
    else do
      let otherExpected := if usesLeanFinalizer then some #[0] else none
      unless mainChoices == #[0] && irChoices == otherExpected && serverChoices == otherExpected do
        refuse "ordinary run module has ambiguous data selection"
      let decls ← ordinaryRunPart ctx name observedO observedI data
      runNames := runNames + decls.size
      unless runNames <= maxRunNames do refuse "run declaration inventory exceeds its aggregate bound"
      for h : j in [:data.constNames.size] do
        let n := data.constNames[j]
        let c := data.constants[j]!
        let text := n.toString
        unless !ordinaryNames.contains n && !ordinaryPrinted.contains text do
          refuse "ordinary declarations are not disjoint across selected modules"
        ordinaryNames := ordinaryNames.insert n
        ordinaryPrinted := ordinaryPrinted.insert text
        -- Lean's actual fresh replay uses env.constants.map₁. Per-module
        -- kernel lookup uses the actual kernel Environment. Require identity
        -- of the live selected ConstantInfo in both, plus its actual index.
        -- A subsumed/replaced object or ambiguous module ownership is not
        -- evidence of coverage even if the two declarations look equivalent.
        unless (env.constants.map₁[n]?).any (ptrEq c) &&
            (env.find? n).any (ptrEq c) &&
            (env.const2ModIdx[n]?).any (fun idx => idx.toNat == i) &&
            (env.constants.map₂.find? n).isNone do
          refuse "ordinary declaration differs from actual finalized constant selection"
      if name == target then
        unless !fresh || decls.isEmpty do refuse "synthetic root has declarations"
        foundTarget := true
      pure (toJson decls)
    let declared ← importsJson data.imports
    let row := Json.mkObj [
      ("module", toJson (← moduleString name)),
      ("import_all", toJson eff.importAll),
      ("is_exported", toJson eff.isExported),
      ("is_meta", toJson eff.isMeta),
      ("has_data", toJson eff.hasData),
      ("ir_phases", toJson (phases eff.irPhases)),
      ("needs_ir_trans", toJson (needsIRTrans mod)),
      ("data_is_module", toJson data.isModule),
      ("declared_imports", declared),
      ("oleans", .arr (observedO.map regionJson)),
      ("ir_parts", .arr (observedI.map regionJson)),
      ("main_data_candidates", toJson mainChoices),
      ("ir_data_candidates", toJson irChoices),
      ("server_data_candidates", toJson serverChoices),
      ("run_declared_names", declaredNames)
    ]
    reportBytes ← reportBudget row reportBytes
    modules := modules.push row
    observedOleans := observedOleans ++ observedO
    observedIr := observedIr ++ observedI
    actualOleans := actualOleans ++ o.map (·.2)
    actualIr := actualIr ++ ir.map (·.2)
  if fresh then
    unless foundTarget do refuse "fresh root is not an ordinary run module"
  else
    unless !seenNames.contains target do refuse "module target appears in its own dependency view"
  -- Lean's finalizer includes the loaded IR in its header; the independent
  -- kernel's finalizer retains only olean regions. Both loaded inventories
  -- are emitted and the actual header order is checked separately.
  let actual := if usesLeanFinalizer then actualOleans ++ actualIr else actualOleans
  let finalized := if usesLeanFinalizer then observedOleans ++ observedIr else observedOleans
  unless actual.size == header.regions.size do refuse "finalized region inventory differs"
  for h : i in [:actual.size] do
    let a := actual[i]
    let some b := header.regions[i]? | refuse "missing finalized region"
    unless a.filePath == b.filePath && a.size == b.size do
      refuse "finalized region order differs from observed groups"
  let direct ← importsJson imports
  let declaredNames ← match targetData[0]? with
    | some (data, _) => do
      let decls ← checkedNames data
      unless runNames + decls.size <= maxRunNames do refuse "run declaration inventory exceeds its aggregate bound"
      for n in data.constNames do
        let text := n.toString
        unless !ordinaryNames.contains n && !ordinaryPrinted.contains text &&
            !env.constants.contains n && !env.const2ModIdx.contains n do
          refuse "standalone target declaration overlaps the finalized import view"
        ordinaryNames := ordinaryNames.insert n
        ordinaryPrinted := ordinaryPrinted.insert text
      pure (toJson decls)
    | none => pure Json.null
  -- A selected toolchain declaration can be subsumed by another module's
  -- declaration; checking only the finalized name map would miss that
  -- overlap. Inspect every actual selected toolchain ModuleData inventory.
  -- The two finalizers also use different actual arrays of codegen metadata
  -- for their constant-to-module index, so reject those collisions too.
  let mut tcNames := 0
  for idx in toolchainRows do
    let some data := header.moduleData[idx]? | refuse "selected toolchain data missing"
    let some modName := names[idx]? | refuse "selected toolchain module missing"
    let some mod := map[modName]? | refuse "selected toolchain state missing"
    let extraData ← if usesLeanFinalizer then do
      let some irData := irData? mod false | refuse "selected toolchain IR data missing"
      pure irData
    else pure data
    tcNames := tcNames + data.constNames.size + extraData.extraConstNames.size
    unless data.constNames.size == data.constants.size && tcNames <= maxToolchainNames do
      refuse "selected toolchain declaration inventory differs or exceeds its bound"
    for h : j in [:data.constNames.size] do
      let n := data.constNames[j]
      unless n == data.constants[j]!.name && !ordinaryNames.contains n &&
          !ordinaryPrinted.contains n.toString do
        refuse "ordinary declaration overlaps the selected toolchain inventory"
    for n in extraData.extraConstNames do
      if ordinaryNames.contains n then
        refuse "ordinary declaration overlaps selected toolchain module-index metadata"
  let replayPart : Option Nat := if fresh then none else some 0
  let schema := if foreign.isSome then "qed.lean4lean-module-import-observation/v2"
    else "qed.module-import-observation/v2"
  let finalizer := if usesLeanFinalizer then "Lean.Environment.finalizeImport"
    else "Lean.Kernel.Environment.finalizeImport"
  let report := [
    ("schema", toJson schema),
    ("lean_githash", toJson Lean.githash),
    ("mode", toJson mode),
    ("target", toJson (← moduleString target)),
    ("roots", toJson (ctx.roots.map (·.toString))),
    ("toolchain_root_index", toJson ctx.toolchain),
    ("effective_search_order", toJson (Array.range ctx.roots.size |>.push ctx.toolchain)),
    ("global_level", toJson ("private" : String)),
    ("import_state", toJson ("isolated-core" : String)),
    ("finalizer", toJson finalizer),
    ("load_ir_sig", toJson false),
    ("finalized_is_module", toJson header.isModule),
    ("trust_level", toJson header.trustLevel.toNat),
    ("direct_imports", direct),
    ("target_loaded_oleans", .arr (targetParts.map regionJson)),
    ("target_replay_part_index", toJson replayPart),
    ("target_run_declared_names", declaredNames),
    ("modules", .arr modules),
    ("finalized_regions", .arr (finalized.map regionJson)),
    ("ambiguous_loaded_data_choices", toJson ambiguous),
    ("ordinary_names_disjoint", toJson true),
    ("ordinary_selected_constants_match", toJson true)
  ]
  return Json.mkObj <| report ++ (match foreign with
    | none => []
    | some f => [
      ("lean4lean_commit", toJson f.commit),
      ("finalized_main_module", toJson (if header.mainModule.isAnonymous then
        (none : Option String) else some header.mainModule.toString))])

-- The measured imports can have unsafe compacted data. This process is
-- isolated by the verifier; its result supplies observations only.
unsafe def run (args : List String) (foreign : Option ForeignFinalizer := none) : IO UInt32 := do
  unless Lean.githash == pin do refuse "qed-view-report requires the exact Lean commit"
  let flag :: targetText :: roots := args |
    refuse "usage: qed-view-report (--fresh QedRoot | --module MODULE) --root ABS [--root ABS ...]"
  let mode ← match flag with
    | "--fresh" => pure "fresh"
    | "--module" => pure "module"
    | _ => refuse "unsupported private-view mode"
  let target := targetText.toName
  unless (← moduleString target) == targetText &&
      ((mode == "fresh" && targetText == "QedRoot") || (mode == "module" && targetText != "QedRoot")) do
    refuse "unsupported target for private-view mode"
  let ctx ← checkedRoots roots
  let report ← measureView ctx mode target foreign
  let text := report.compress
  unless text.utf8ByteSize + 1 <= maxReportBytes do
    refuse "private-view report exceeds the output bound"
  IO.println text
  return 0

end QedViewObservation
