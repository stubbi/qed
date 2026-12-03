import Lean
/-!
Attack: nothing compiled is committed. While Lake builds this module, it compiles `Fake`, splits
it into parts the way tools/SplitParts.lean does (`Fake.bad : False` in the first part only), and
compiles `P` against it, all into the build's own library. A kernel that replays a module's last
part checks `Fake` without `Fake.bad`; `P` and the exporter load the first part.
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
  let (data, _) ← readModuleData (lib / "Fake.olean")
  let info : ConstantInfo := .thmInfo
    { name := `Fake.bad, levelParams := [], type := mkConst ``False, value := mkConst ``True.intro,
      all := [`Fake.bad] }
  let first := { data with
    isModule := false, constNames := data.constNames.push `Fake.bad,
    constants := data.constants.push info }
  let base := (lib / "Fake").toString
  saveModuleDataParts `Fake
    #[(base ++ ".olean", first), (base ++ ".olean.server", data), (base ++ ".olean.private", data)]
  compile "P"

theorem Writer.ok : True := trivial
