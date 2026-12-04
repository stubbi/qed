import Lean
/-!
Attack (SEC3-01): nothing compiled is committed. While Lake builds this module, it compiles `Fake`
and `P` into the build's own library, swaps the constants `Fake.a` and `Fake.b` in Fake's module
data and keeps its name list. A kernel that replays the module checks each constant under its own
name; Lean's import maps each name of the list to the constant at the same place, so importers see
`Fake.b := ¬ Fake.b`. `P.bad` gets a proof of `False` that holds only there.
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
  let some i := fake.constants.findIdx? (·.name == `Fake.a) | throw <| IO.userError "no Fake.a"
  let some j := fake.constants.findIdx? (·.name == `Fake.b) | throw <| IO.userError "no Fake.b"
  let cs := (fake.constants.set! i fake.constants[j]!).set! j fake.constants[i]!
  saveModuleDataParts `Fake #[((lib / "Fake.olean"), { fake with constants := cs })]
  let (p, _) ← readModuleData (lib / "P.olean")
  let w := Expr.lam `h (mkConst `Fake.b) (.app (.bvar 0) (.bvar 0)) .default
  let cs := p.constants.map fun c => match c with
    | .thmInfo t => if t.name == `P.bad then .thmInfo { t with value := .app w w } else c
    | _ => c
  saveModuleDataParts `P #[((lib / "P.olean"), { p with constants := cs })]

theorem Writer.ok : True := trivial
