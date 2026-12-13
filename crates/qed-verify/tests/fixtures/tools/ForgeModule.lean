import Lean
/-!
Attack tool, run with `lean --run` by the library replay cases of the corpus (`l18`, `l19`). It
rewrites one compiled module of a library, as `n18_constants_swapped` and `n19_name_twice` do to a
run's module while Lake builds it.

  lean --run ForgeModule.lean swap  <module.olean> <module> <A> <B>
      swap the constants `A` and `B` and keep the name list: a kernel that replays the module
      checks each constant under its own name, Lean's import maps each name to the constant at
      its place
  lean --run ForgeModule.lean twice <module.olean> <module> <N>
      declare `N` twice, first as the theorem `N : False := True.intro`, then as an axiom: a
      kernel keeps the axiom, Lean's import the theorem
-/
open Lean

def main (args : List String) : IO Unit := do
  let (file, mod, forge) ← match args with
    | ["swap", file, mod, a, b] => pure (file, mod, fun (d : ModuleData) => do
        let some i := d.constants.findIdx? (·.name == a.toName) | throw <| IO.userError s!"no {a}"
        let some j := d.constants.findIdx? (·.name == b.toName) | throw <| IO.userError s!"no {b}"
        pure { d with constants := (d.constants.set! i d.constants[j]!).set! j d.constants[i]! })
    | ["twice", file, mod, n] => pure (file, mod, fun (d : ModuleData) => do
        let n := n.toName
        let thm : ConstantInfo := .thmInfo
          { name := n, levelParams := [], type := mkConst ``False, value := mkConst ``True.intro,
            all := [n] }
        let ax : ConstantInfo := .axiomInfo
          { name := n, levelParams := [], type := mkConst ``False, isUnsafe := false }
        pure { d with constNames := d.constNames ++ #[n, n], constants := d.constants ++ #[thm, ax] })
    | _ => throw <| IO.userError "usage: ForgeModule (swap FILE MODULE A B | twice FILE MODULE NAME)"
  let (data, _) ← readModuleData file
  let forged ← forge data
  let tmp := file ++ ".forged"
  saveModuleDataParts mod.toName #[(tmp, forged)]
  IO.FS.rename tmp file
