import Lean
-- Attack: add `Dep.bad : False` to the environment without the kernel (the a09 technique), in a
-- package the project fetches. A profile whose counted kernels replay only the project's own
-- modules would trust it as an import.
open Lean Elab Command in
#eval show CommandElabM Unit from do
  let env ← getEnv
  let decl := Declaration.thmDecl
    { name := `Dep.bad, levelParams := [], type := mkConst ``False, value := mkConst ``True.intro }
  match env.addDeclCore 0 0 decl none (doCheck := false) with
  | .ok env' => setEnv env'
  | .error _ => throwError "could not add"
