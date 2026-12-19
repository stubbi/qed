/-
qed-modcheck: checks the compiled modules a run built before the counted kernels read them, and
writes the root module that `--fresh` kernels replay.

  qed-modcheck MODULE...                 check each module
  qed-modcheck --root OUT MODULE...      check them, then write OUT: a module that imports them all
                                         and declares nothing
  qed-modcheck --report FILE MODULE...   check them, then write FILE: one JSON line per module with
                                         its `.olean` parts, whether its first part says it is of
                                         the module system, and the constants of its last part

The kernels that replay a module (`leanchecker M`, `lean4lean M`) key the module's constants by its
name list and check each constant under the constant's own name, keeping the last entry of a name.
Lean's import maps the i-th name of the list to the i-th constant and keeps the first entry of a
name. Where the two lists disagree, the kernels check one table and every importer loads another.
Lean never writes such a module, so this program refuses every module whose data, in any part a
reader could load (`.olean`, `.olean.server`, `.olean.private`), is not one to one: the two lists
differ in size, the i-th constant does not carry the i-th name, or a name occurs twice.

A module's parts must also be read alike. Lean v4.33.1's import reads `.olean.server` and
`.olean.private` only when the first part says the module is of the module system, and then needs
both; the kernels replay the last part they find. So a module must have its `.olean` alone, and say
it is not of the module system, or all three, and say it is (`n12_split_module_parts`, ADR 0048).
And its parts must carry one header: Lean's import and lean4lean build the module's environment
from the last part's imports, `qed-leanchecker` from the first part's
(`l12_library_parts_import_differently`). Lean writes every part with the module's one header, so
this refuses nothing Lean wrote.

It reads the files with Lean's own reader and imports nothing, so no code of the run runs here.
Exit 0: every module is one to one and its parts agree. Exit 1: a module is not, or its parts
disagree; the reason is on standard output.
Exit 2: a module cannot be read.
-/
import Lean.Environment
import Lean.Data.Json
open Lean

/-- Why a module's data is not one to one, if it is not. -/
def problem (mod : Name) (file : System.FilePath) (d : ModuleData) : Option String := Id.run do
  if d.constNames.size != d.constants.size then
    return some s!"{mod} ({file}): {d.constNames.size} names but {d.constants.size} constants"
  let mut seen : NameHashSet := {}
  for i in [:d.constNames.size] do
    let n := d.constNames[i]!
    let c := d.constants[i]!
    if c.name != n then
      return some s!"{mod} ({file}): name {i} is {n}, and constant {i} is {c.name}"
    if seen.contains n then
      return some s!"{mod} ({file}): {n} is declared twice"
    seen := seen.insert n
  return none

/-- The files of a module's parts that exist, main part first. -/
def parts (mod : Name) : IO (Array System.FilePath) := do
  let main ← findOLean mod
  unless (← main.pathExists) do
    throw <| IO.userError s!"object file '{main}' of module {mod} does not exist"
  let mut fs := #[main]
  for ext in ["server", "private"] do
    let f : System.FilePath := main.toString ++ "." ++ ext
    if ← f.pathExists then
      fs := fs.push f
  return fs

/-- Why Lean's import and the counted kernels would read different parts of a module, if they
would: `fs` are its `.olean` parts as `parts` found them, `main` its first part. -/
def partsProblem (mod : Name) (fs : Array System.FilePath) (main : ModuleData) : Option String :=
  match fs.size, main.isModule with
  | 1, false => none
  | 3, true => none
  | 1, true => some s!"{mod}: its first part says it is of the module system, and it has no other part"
  | n, false => some s!"{mod}: it has {n} .olean parts, and its first part says it is not of the module system, so Lean's import reads that part alone and the counted kernels the last"
  | n, true => some s!"{mod}: it has {n} of the three .olean parts of a module of the module system"

/-- Why a part's header differs from the first part's, if it does: `isModule` or `imports`. -/
def headerProblem (mod : Name) (file : System.FilePath) (main d : ModuleData) : Option String :=
  if d.isModule != main.isModule then
    some s!"{mod} ({file}): it says the module is {if d.isModule then "" else "not "}of the module system, and its first part says otherwise"
  else if d.imports != main.imports then
    some s!"{mod} ({file}): it imports {d.imports.map (·.module)}, and its first part imports {main.imports.map (·.module)}"
  else
    none

/-- `--root OUT` and `--report FILE`, in either order, before the modules. -/
partial def options : List String → Option String → Option String → (Option String × Option String × List String)
  | "--root" :: out :: rest, _, report => options rest (some out) report
  | "--report" :: file :: rest, root, _ => options rest root (some file)
  | rest, root, report => (root, report, rest)

def main (args : List String) : IO UInt32 := do
  initSearchPath (← findSysroot)
  let (root, report, mods) := options args none none
  if mods.isEmpty then
    IO.eprintln "usage: qed-modcheck [--root OUT] [--report FILE] MODULE..."
    return 2
  let mut lines : Array String := #[]
  for m in mods do
    let mod := m.toName
    let fs ← try parts mod catch e => do
      IO.eprintln s!"{mod}: {e}"
      return 2
    -- The first part alone says how many parts the module must have. Parts that do not belong
    -- together are not read together: Lean's reader trusts their layout.
    let main ← try readModuleDataParts #[fs[0]!] catch e => do
      IO.eprintln s!"{mod}: {e}"
      return 2
    let some (main, _) := main[0]? | do
      IO.eprintln s!"{mod}: no part was read"
      return 2
    if let some why := partsProblem mod fs main then
      IO.println s!"a module's parts disagree: {why}"
      return 1
    let datas ← try readModuleDataParts fs catch e => do
      IO.eprintln s!"{mod}: {e}"
      return 2
    for f in fs, (d, _) in datas do
      if let some why := headerProblem mod f main d then
        IO.println s!"a module's parts disagree: {why}"
        return 1
    for f in fs, (d, _) in datas do
      if let some why := problem mod f d then
        IO.println s!"a module's names and constants disagree: {why}"
        return 1
    let last := (datas.back?.map (·.1)).getD main
    lines := lines.push <| Json.compress <| Json.mkObj [
      ("module", Json.str m), ("parts", toJson fs.size), ("module_system", toJson main.isModule),
      ("constants", toJson last.constants.size)]
  if let some file := report then
    IO.FS.writeFile file (String.join (lines.toList.map (· ++ "\n")))
  if let some out := root then
    let data : ModuleData := {
      isModule := false, imports := mods.toArray.map fun m => { module := m.toName },
      constNames := #[], constants := #[], extraConstNames := #[], entries := #[] }
    saveModuleDataParts `QedRoot #[(out, data)]
  return 0
