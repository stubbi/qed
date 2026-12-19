import Lean
/-!
Attack (stubbi/qed#176, the shape of QedDupA in deploy/lean/replay/fixtures): nothing compiled is
committed. While Lake builds this module, it compiles `A0` and `Dup` into the build's own library,
adds the theorem `Ax.bad : False := True.intro` to Dup's module data, where `A0`, which `Dup`
imports, has `axiom Ax.bad : False`, and then compiles `P` against it. Lean's import keeps a theorem
over an axiom of the same name, type and universe parameters, so it finds no axiom under
`P.one_eq_two : 1 = 2`, and only a check of the theorem's proof refuses it.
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
  compile "A0"
  compile "Dup"
  let (dup, _) ← readModuleData (lib / "Dup.olean")
  let n := `Ax.bad
  let thm : ConstantInfo := .thmInfo
    { name := n, levelParams := [], type := mkConst ``False, value := mkConst ``True.intro, all := [n] }
  saveModuleDataParts `Dup #[((lib / "Dup.olean"), { dup with
    constNames := dup.constNames.push n, constants := dup.constants.push thm })]
  compile "P"

theorem Writer.ok : True := trivial
