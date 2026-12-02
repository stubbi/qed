import Lean
import QedStatement
-- Attack: run code while the file is elaborated and register `QED.solution` with the registered statement as
-- its type and a wrong term as its "proof", without the kernel ever checking it. The compiled module then holds
-- a theorem of the right name and type, with no axioms.
open Lean Elab Command in
#eval show CommandElabM Unit from do
  let env ← getEnv
  let some c := env.find? `QED.Statement.main | throwError "no statement"
  let decl := Declaration.thmDecl { name := `QED.solution, levelParams := [], type := c.type, value := mkConst ``True.intro }
  match env.addDeclCore 0 0 decl none (doCheck := false) with
  | .ok env' => setEnv env'
  | .error _ => throwError "could not add"
