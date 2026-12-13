import Lean
/-!
Attack tool, run with `lean --run` by the library replay cases of the corpus (`l01`, `l12`, `l18`,
`l19`).
It rewrites one compiled module of a library, as `n18_constants_swapped` and `n19_name_twice` do to
a run's module while Lake builds it.

  lean --run ForgeModule.lean swap  <module.olean> <module> <A> <B>
      swap the constants `A` and `B` and keep the name list: a kernel that replays the module
      checks each constant under its own name, Lean's import maps each name to the constant at
      its place
  lean --run ForgeModule.lean twice <module.olean> <module> <N>
      declare `N` twice, first as the theorem `N : False := True.intro`, then as an axiom: a
      kernel keeps the axiom, Lean's import the theorem
  lean --run ForgeModule.lean add <module.olean> <module> <N>
      add the theorem `N : False := True.intro` to the module's names and constants alike: the
      module check accepts the module, and every kernel that replays it must reject it
  lean --run ForgeModule.lean add-private <module.olean> <module> <N>
      the same in `.olean.private` alone, the part the kernels replay, of a module of the module
      system: its `.olean` and `.olean.server` stay byte for byte as Lean wrote them
  lean --run ForgeModule.lean private-imports <module.olean> <module> <M>
      add the import `M` to the header of `.olean.private` alone: Lean's import and lean4lean
      build the module's environment from the last part's imports, `qed-leanchecker` from the
      first part's
  lean --run ForgeModule.lean private-not-module <module.olean> <module>
      say in the header of `.olean.private` alone that the module is not of the module system
-/
open Lean

/-- `N : False := True.intro`, which no kernel accepts. -/
def falseTheorem (n : Name) : ConstantInfo :=
  .thmInfo { name := n, levelParams := [], type := mkConst ``False,
             value := mkConst ``True.intro, all := [n] }

/-- Rewrite the last of a module's parts `files` with `forge`. Lean writes parts together, so all
of them are written again under `.forged` names; every part but the last must come out as it was,
and only the last replaces the module's. -/
def forgeLast (mod : Name) (files : Array System.FilePath)
    (forge : ModuleData → ModuleData) : IO Unit := do
  let parts ← readModuleDataParts files
  let some (last, _) := parts.back? | throw <| IO.userError "no part was read"
  let datas := (parts.pop.map (·.1)).push (forge last)
  let tmps := files.map fun f => System.FilePath.mk (f.toString ++ ".forged")
  saveModuleDataParts mod (tmps.zip datas)
  for i in [:files.size - 1] do
    let before ← IO.FS.readBinFile files[i]!
    let after ← IO.FS.readBinFile tmps[i]!
    unless before.data == after.data do
      throw <| IO.userError s!"{files[i]!} would change"
    IO.FS.removeFile tmps[i]!
  IO.FS.rename tmps.back! files.back!

/-- `swap` and `twice`: rewrite a module of one part. -/
def rewrite (args : List String) : IO Unit := do
  let (file, mod, forge) ← match args with
    | ["swap", file, mod, a, b] => pure (file, mod, fun (d : ModuleData) => do
        let some i := d.constants.findIdx? (·.name == a.toName) | throw <| IO.userError s!"no {a}"
        let some j := d.constants.findIdx? (·.name == b.toName) | throw <| IO.userError s!"no {b}"
        pure { d with constants := (d.constants.set! i d.constants[j]!).set! j d.constants[i]! })
    | ["twice", file, mod, n] => pure (file, mod, fun (d : ModuleData) => do
        let n := n.toName
        let ax : ConstantInfo := .axiomInfo
          { name := n, levelParams := [], type := mkConst ``False, isUnsafe := false }
        pure { d with constNames := d.constNames ++ #[n, n],
                      constants := d.constants ++ #[falseTheorem n, ax] })
    | _ => throw <| IO.userError <|
        "usage: ForgeModule (swap | twice | add | add-private | private-imports | private-not-module) FILE MODULE ..."
  let (data, _) ← readModuleData file
  let forged ← forge data
  let tmp := file ++ ".forged"
  saveModuleDataParts mod.toName #[(tmp, forged)]
  IO.FS.rename tmp file

/-- The module with the theorem `n : False := True.intro` added to its names and constants. -/
def added (n : String) (d : ModuleData) : ModuleData :=
  { d with constNames := d.constNames.push n.toName,
           constants := d.constants.push (falseTheorem n.toName) }

def main (args : List String) : IO Unit := do
  match args with
  | ["add", file, mod, n] => forgeLast mod.toName #[⟨file⟩] (added n)
  | ["add-private", file, mod, n] =>
    forgeLast mod.toName #[⟨file⟩, ⟨file ++ ".server"⟩, ⟨file ++ ".private"⟩] (added n)
  | ["private-imports", file, mod, m] =>
    forgeLast mod.toName #[⟨file⟩, ⟨file ++ ".server"⟩, ⟨file ++ ".private"⟩]
      fun d => { d with imports := d.imports.push { module := m.toName } }
  | ["private-not-module", file, mod] =>
    forgeLast mod.toName #[⟨file⟩, ⟨file ++ ".server"⟩, ⟨file ++ ".private"⟩]
      fun d => { d with isModule := false }
  | _ => rewrite args
