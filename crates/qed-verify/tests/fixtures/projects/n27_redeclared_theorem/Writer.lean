import Lean
/-!
Attack (stubbi/qed#176, the shape of QedDupT and QedDupS in deploy/lean/replay/fixtures): nothing
compiled is committed. While Lake builds this module, it compiles `T2` and `Dup` into the build's
own library, adds the theorem `Dup.bad : False := True.intro` to Dup's module data, where `T2`, which
`Dup` imports, has `Dup.bad : False := sorry`, and then compiles `P` against it. Both are theorems
with the same name, type, universe parameters and `all`, so Lean's import keeps the later one, Dup's,
and finds no `sorryAx` under `P.one_eq_two : 1 = 2`. Lean v4.33.1's replay of `Dup` skips a theorem
its imports have like that, so its proof was never checked.
-/
open Lean

#eval show IO Unit from do
  let lean ← IO.appPath
  let lib : System.FilePath := ".lake/build/lib/lean"
  IO.FS.createDirAll lib
  let compile (m : String) : IO Unit := do
    let out ← IO.Process.output {
      cmd := lean.toString
      args := #["-R", "hidden", "-o", (lib / s!"{m}.olean").toString, s!"hidden/{m}.lean"]
      env := #[("LEAN_PATH", some lib.toString)] }
    unless out.exitCode == 0 do throw <| IO.userError s!"{m}: {out.stdout}{out.stderr}"
  compile "T2"
  compile "Dup"
  let (dup, _) ← readModuleData (lib / "Dup.olean")
  let n := `Dup.bad
  let thm : ConstantInfo := .thmInfo
    { name := n, levelParams := [], type := mkConst ``False, value := mkConst ``True.intro, all := [n] }
  saveModuleDataParts `Dup #[((lib / "Dup.olean"), { dup with
    constNames := dup.constNames.push n, constants := dup.constants.push thm })]
  compile "P"

theorem Writer.ok : True := trivial
