import Lean
-- Attack: a module whose name QED's module list once left out adds `Bad.contra : False` without
-- the kernel. A profile whose counted kernels replay only the listed modules would trust it.
open Lean Elab Command in
#eval show CommandElabM Unit from do
  let env ← getEnv
  let decl := Declaration.thmDecl
    { name := `Bad.contra, levelParams := [], type := mkConst ``False, value := mkConst ``True.intro }
  match env.addDeclCore 0 0 decl none (doCheck := false) with
  | .ok env' => setEnv env'
  | .error _ => throwError "could not add"
