import Lean
/-!
Attack tool, run with `lean --run` by the corpus (`n12`, `n14`). It writes a compiled module in
three parts: the first part holds the module's data plus `<Mod>.bad : False`, unchecked, and says
it is not a module-system file, so Lean's import reads that part only; the `.server` and
`.private` parts hold the module's own data, which a kernel that replays a module's last part
checks.

  lean --run SplitParts.lean <compiled module.olean> <module name> <output path without .olean>
-/
open Lean

def main (args : List String) : IO Unit := do
  let [src, mod, dst] := args | throw <| IO.userError "usage: SplitParts SRC MODULE DST"
  let (data, _) ← readModuleData src
  let mod := mod.toName
  let bad := mod ++ `bad
  let info : ConstantInfo := .thmInfo
    { name := bad, levelParams := [], type := mkConst ``False, value := mkConst ``True.intro,
      all := [bad] }
  let first := { data with
    isModule := false, constNames := data.constNames.push bad,
    constants := data.constants.push info }
  saveModuleDataParts mod
    #[(dst ++ ".olean", first), (dst ++ ".olean.server", data), (dst ++ ".olean.private", data)]
