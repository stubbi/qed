import Lean.Util.Path

open Lean System

/-!
The modules a kernel's command line names, found without listing the search path.

`leanchecker` and lean4lean take module names as prefixes: `Mathlib.Data` means every module under
it. They find those modules by listing every `.olean` of the whole search path and resolving the
real path of each one against every directory of it. With Mathlib's search path that is about a
million `readlink` calls, which took several seconds natively and over a minute under gVisor in
production, for each module a run replays (stubbi/qed#163, ADR 0022). `under` gives the same
modules from the target's own file and directory in each search path directory, and leaves
everything else of the two programs as it is.
-/

namespace QedModules

/-- `dir` followed by the components of `mod`, or none for a name with a numeric component, which
no module file has. -/
private def pathOf (dir : FilePath) : Name → Option FilePath
  | .anonymous => some dir
  | .str p s => (pathOf dir p).map (· / s)
  | .num .. => none

/-- The module that `file`, a path under `dir` ending in `.olean`, holds, with `dir` the directory
of module `base`. -/
private def nameUnder (base : Name) (dir file : FilePath) : Name :=
  let rel : FilePath := ⟨(file.toString.drop (dir.toString.length + 1)).copy⟩
  (rel.withExtension "").components.foldl Name.mkStr base

/-- Every module whose name `target` is a prefix of (`Name.isPrefixOf`) and whose `.olean` is in
a directory of `sp`: `target` itself and the modules in `target`'s directory, at any depth. -/
def under (sp : System.SearchPath) (target : Name) : IO (List Name) := do
  let mut found : List Name := []
  for dir in sp do
    let some base := pathOf dir target
      | throw <| IO.userError s!"{target} has a numeric component, which no module name has"
    if (← (base.addExtension "olean").pathExists) then
      found := found.insert target
    if (← base.isDir) then
      for file in (← base.walkDir) do
        if file.extension == some "olean" then
          found := found.insert (nameUnder target base file)
  return found

end QedModules
