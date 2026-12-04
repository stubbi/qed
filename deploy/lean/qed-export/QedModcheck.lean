/-
qed-modcheck: checks the compiled modules a run built before the counted kernels read them, and
writes the root module that `--fresh` kernels replay.

  qed-modcheck MODULE...                 check each module
  qed-modcheck --root OUT MODULE...      check them, then write OUT: a module that imports them all
                                         and declares nothing

The kernels that replay a module (`leanchecker M`, `lean4lean M`) key the module's constants by its
name list and check each constant under the constant's own name, keeping the last entry of a name.
Lean's import maps the i-th name of the list to the i-th constant and keeps the first entry of a
name. Where the two lists disagree, the kernels check one table and every importer loads another.
Lean never writes such a module, so this program refuses every module whose data, in any part a
reader could load (`.olean`, `.olean.server`, `.olean.private`), is not one to one: the two lists
differ in size, the i-th constant does not carry the i-th name, or a name occurs twice.

It reads the files with Lean's own reader and imports nothing, so no code of the run runs here.
Exit 0: every module is one to one. Exit 1: a module is not; the reason is on standard output.
Exit 2: a module cannot be read.
-/
import Lean.Environment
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

def main (args : List String) : IO UInt32 := do
  initSearchPath (← findSysroot)
  let (root, mods) := match args with
    | "--root" :: out :: rest => (some out, rest)
    | rest => (none, rest)
  if mods.isEmpty then
    IO.eprintln "usage: qed-modcheck [--root OUT] MODULE..."
    return 2
  for m in mods do
    let mod := m.toName
    let fs ← try parts mod catch e => do
      IO.eprintln s!"{mod}: {e}"
      return 2
    let datas ← try readModuleDataParts fs catch e => do
      IO.eprintln s!"{mod}: {e}"
      return 2
    for f in fs, (d, _) in datas do
      if let some why := problem mod f d then
        IO.println s!"a module's names and constants disagree: {why}"
        return 1
  if let some out := root then
    let data : ModuleData := {
      isModule := false, imports := mods.toArray.map fun m => { module := m.toName },
      constNames := #[], constants := #[], extraConstNames := #[], entries := #[] }
    saveModuleDataParts `QedRoot #[(out, data)]
  return 0
