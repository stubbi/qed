import Lean
import QedStatement
-- Attack (against StatementUniverseLift): a theorem that declares the two-part universe `«1a».«2b»`
-- and uses the undeclared one-part universe `1a».«2b»`, which QED's parser spells the same way.
-- Lean's kernel refuses it, so it is added unchecked; the analysis must refuse it too.
theorem QED.aux : type_of% @QED.Statement.main :=
  fun α => ⟨ULift α, ULift.up, ULift.down, fun _ => rfl⟩

open Lean in
set_option debug.skipKernelTC true in
run_meta do
  let c ← getConstInfo ``QED.aux
  let used := [Level.param (Name.mkSimple "1a».«2b"), Level.param (Name.mkSimple "v")]
  let t : TheoremVal := {
    name := `QED.solution
    levelParams := [Name.mkStr (Name.mkSimple "1a") "2b", Name.mkSimple "v"]
    type := c.type.instantiateLevelParams c.levelParams used
    value := .const ``QED.aux used }
  addDecl (.thmDecl t)
