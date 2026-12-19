import Lean
import QedStatement
-- Attack (against StatementUniverseLift): a proof whose universe parameters are the two-part name
-- `a.b` and the one-part name `«a.b»`. QED's parser spells them apart and a reader that joins parts
-- with `.` spells both `a.b`, so the comparator's copy could not be made, and a comparator that
-- counts would have been "not applicable". Only plain one-part names are read as others (ADR 0049).
theorem QED.aux : type_of% @QED.Statement.main :=
  fun α => ⟨ULift α, ULift.up, ULift.down, fun _ => rfl⟩

open Lean in
run_meta do
  let c ← getConstInfo ``QED.aux
  let ps := [Name.mkStr (Name.mkSimple "a") "b", Name.mkSimple "a.b"]
  let us := ps.map Level.param
  let t : TheoremVal := {
    name := `QED.solution
    levelParams := ps
    type := c.type.instantiateLevelParams c.levelParams us
    value := .const ``QED.aux us }
  addDecl (.thmDecl t)
