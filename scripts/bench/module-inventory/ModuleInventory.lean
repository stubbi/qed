/-
Research reader for ordinary local Lean v4.33.1 builds only.
It reads explicitly named file groups, not a candidate import environment.
This inventory is not a verifier, package admission or kernel replay check.
-/
import Lean.Environment
import Lake.Build.Trace

open Lean

private def importJson (i : Import) : Json :=
  Json.mkObj [
    ("module", toJson i.module.toString),
    ("import_all", toJson i.importAll),
    ("is_exported", toJson i.isExported),
    ("is_meta", toJson i.isMeta)
  ]

private def importsJson (d : ModuleData) : IO Json := do
  if d.imports.size > 256 then
    throw <| IO.userError "too many direct imports for the research reader"
  for i in d.imports do
    if i.module.toString.utf8ByteSize > 512 then
      throw <| IO.userError "an import name exceeds the research reader's bound"
  return .arr (d.imports.map importJson)

private def sameHeader (a b : ModuleData) : Bool :=
  a.isModule == b.isModule && a.imports == b.imports

/-- Lean 4.33.1's ordinary writeModule reserves a default ModuleData in .ir.sig.
    Separate leanir compilation replaces it with a populated signature. -/
private def defaultIRSig (d : ModuleData) : Bool :=
  !d.isModule && d.imports.isEmpty && d.constNames.isEmpty &&
  d.constants.isEmpty && d.extraConstNames.isEmpty && d.entries.isEmpty

private def partJson (role : String) (file : System.FilePath)
    (base data : ModuleData) : IO Json := do
  let status ←
    if sameHeader base data then pure "matches_main"
    else if role == "ir.sig" && defaultIRSig data then pure "default_ir_sig_placeholder"
    else throw <| IO.userError s!"module part header disagrees with main: {role}"
  let imports ← importsJson data
  let lakeHash ← Lake.computeBinFileHash file
  return Json.mkObj [
    ("role", toJson role),
    ("is_module", toJson data.isModule),
    ("imports", imports),
    ("header_status", toJson status),
    ("lake_hash", toJson lakeHash.hex)
  ]

def main (args : List String) : IO UInt32 := do
  let name :: rest := args | throw <| IO.userError "expected a module name and its part files"
  let files : Array System.FilePath := rest.toArray.map System.FilePath.mk
  unless files.size == 1 || files.size == 5 do
    throw <| IO.userError "expected one main file or all five ordered module-system parts"
  let split := files.size == 5
  -- Lean's own readers require the parts from one saveModuleDataParts call in prefix order.
  -- The olean and IR pairs are separate chains, even for the same module.
  let olean <- readModuleDataParts (files.extract 0 (if split then 3 else 1))
  let some (base, _) := olean[0]? | throw <| IO.userError "no main module data"
  unless base.isModule == split do
    throw <| IO.userError "module system flag disagrees with the complete part set"
  let ir <- if split then readModuleDataParts (files.extract 3 5) else pure #[]
  let loaded := olean ++ ir
  unless loaded.size == files.size do
    throw <| IO.userError "module data part count differs from file count"
  let roles := if split then #["olean", "olean.server", "olean.private", "ir.sig", "ir"] else #["olean"]
  let mut parts := #[]
  for i in [:files.size] do
    let some (data, _) := loaded[i]? | throw <| IO.userError "missing loaded module part"
    let some role := roles[i]? | throw <| IO.userError "unexpected module part index"
    let some file := files[i]? | throw <| IO.userError "missing module part file"
    parts := parts.push (← partJson role file base data)
  let imports <- importsJson base
  IO.println <| (Json.mkObj [
    ("module", toJson name),
    ("is_module", toJson base.isModule),
    ("imports", imports),
    ("parts", .arr parts)
  ]).compress
  return 0
