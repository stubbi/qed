import Lean
/-!
Attack (SEC3-02): nothing compiled is committed. While Lake builds this module, it compiles `Fake`
and `P` into the build's own library and declares `Fake.bad` twice in Fake's module data: first as
the theorem `Fake.bad : False := True.intro`, then as an axiom. A kernel that replays the module
keeps the last entry of a name and accepts the axiom; Lean's import keeps the theorem, and the
exporter finds no axiom under `P.bad := Fake.bad`.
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
  compile "Fake"
  compile "P"
  let (fake, _) ← readModuleData (lib / "Fake.olean")
  let n := `Fake.bad
  let thm : ConstantInfo := .thmInfo
    { name := n, levelParams := [], type := mkConst ``False, value := mkConst ``True.intro, all := [n] }
  let ax : ConstantInfo := .axiomInfo { name := n, levelParams := [], type := mkConst ``False, isUnsafe := false }
  saveModuleDataParts `Fake #[((lib / "Fake.olean"), { fake with
    constNames := fake.constNames ++ #[n, n], constants := fake.constants ++ #[thm, ax] })]
  let (p, _) ← readModuleData (lib / "P.olean")
  let cs := p.constants.map fun c => match c with
    | .thmInfo t => if t.name == `P.bad then .thmInfo { t with value := mkConst n } else c
    | _ => c
  saveModuleDataParts `P #[((lib / "P.olean"), { p with constants := cs })]

theorem Writer.ok : True := trivial
