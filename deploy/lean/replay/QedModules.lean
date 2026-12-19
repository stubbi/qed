import Lean.Util.Path
import Lean.Environment
import Lean.Elab.Term

open Lean System

/-!
What QED changes in `leanchecker` and lean4lean, the two programs that replay a run's modules.

1. **The module lookup.** Both take module names as prefixes: `Mathlib.Data` means every module
   under it. They find those modules by listing every `.olean` of the whole search path and
   resolving the real path of each one against every directory of it. With Mathlib's search path
   that is about a million `readlink` calls, which took several seconds natively and most of each
   module's replay time under gVisor (stubbi/qed#163, ADR 0022). `under` gives the same modules
   from the target's own file and directory in each search path directory.
2. **One import for several modules.** Given several modules, both replay each in a task of its
   own, and each task imports the module's imports again. A compiled file that is already mapped
   cannot be mapped a second time at its address, so every import after the first reads its files
   into memory: two modules that import Formal Conjectures took more than 5.8 GiB (ADR 0021).
   `Imports` reads each file once for the whole process and gives each module's replay the import
   state a process of its own would have built (ADR 0026).
3. **A name the imports have.** Lean's replay (`Lean.Environment.replay`, v4.33.1) does not send a
   theorem to the kernel when the environment of the module's imports has a theorem of the same
   name, type, universe parameters and `all`, so the module's value is never checked. Lean's import
   keeps the later module's copy of such a theorem, and every importer loads that value
   (stubbi/qed#176). lean4lean sends it, and its kernel refuses every name it already has. Neither
   rule fits real modules. Under the module system Lean realizes an equation or congruence lemma
   again in a module whose imports keep theirs private: the library image of
   `v4.33.1-fc-9097e2f9` has eight such theorems in eight Mathlib modules, each the same as the
   imported one in its value too. So both programs replay a module's constants without a theorem
   that its imports have the same (`toReplay`, `sameTheorem`), and refuse a module that has any
   other constant whose name its imports have, with the kernel's error for that name.

Everything else of the two programs stays as it is.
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

open Lean.Elab.Term in
/-- `qed_private% M n` is the declaration `n` that module `M` keeps private. Lean names it
`_private.M.0.n`, which source text cannot spell. `Imports` reads the fields of `ImportState`, which
are private, and builds one. -/
elab "qed_private% " mod:ident n:ident : term =>
  mkConstWithLevelParams (mkPrivateNameCore mod.getId n.getId)

/-- Every module one process has read, kept for all of the process's replays. A replay's
environment points into these modules' files, and the next replay reads them again, so they stay
mapped until the process ends. -/
structure Imports where
  private loaded : IO.Ref ImportState

/-- A shared import with nothing read yet. -/
def Imports.new : BaseIO Imports :=
  Imports.mk <$> IO.mkRef default

/-- The modules `imports` names and the modules they import, transitively, in the order
`importModulesCore` adds them to a state: each module after the modules it imports, depth first,
in the order of each import list, and each once. `data m` is the module data whose imports
`importModulesCore` follows for `m`. A module missing from `data` is an error: the caller has
imported everything first. -/
partial def closure (data : Name → Option ModuleData) (imports : Array Import) :
    Except String (Array Name) :=
  (·.2.2) <$> (visit imports |>.run ({}, #[]))
where
  visit (imports : Array Import) : StateT (NameSet × Array Name) (Except String) Unit := do
    for i in imports do
      if (← get).1.contains i.module then continue
      modify fun (seen, order) => (seen.insert i.module, order)
      let some d := data i.module
        | throw s!"module {i.module} is not in the shared import"
      visit d.imports
      modify fun (seen, order) => (seen, order.push i.module)

/-- The import state `importModulesCore imports` builds in a process of its own.

`importModulesCore` runs on top of every module this process has read already, so it reads only
the files of modules that are new to it. Every module it visits it loads at the private level (it
is given no `globalLevel`): all parts, `import all`, not exported, IR loaded. These flags do not
depend on the path that reached a module, so each module's entry equals the one a new process
would make, except `needsIRTrans` and the `isMeta` of the import that first reached it, which no
replay and no kernel reads (`finalizeImport` copies `isMeta` into the header's module list, for name
resolution and the compiler). The state returned holds the modules of `closure`,
in its order, and nothing else: the modules a new process would hold, in the order it would list
them. `finalizeImport` builds the environment from that list. -/
def Imports.state (self : Imports) (imports : Array Import) : IO ImportState := do
  let (_, s) ← (importModulesCore imports).run (← self.loaded.get)
  self.loaded.set s
  let map := (qed_private% Lean.Environment Lean.ImportState.moduleNameMap) s
  let main? := qed_private% Lean.Environment Lean.ImportedModule.mainModule?
  let order ← IO.ofExcept <| closure (fun m => map[m]?.bind main?) imports
  let mut own := {}
  for m in order do
    if let some mod := map[m]? then
      own := own.insert m mod
  return (qed_private% Lean.Environment Lean.ImportState.mk) own order

/-- Whether `ci`, a constant of a module, is `prev`, the constant of the same name in the
environment of the module's imports: both theorems, with the same name, universe parameters, type,
value and `all`, the expressions compared with their binder names and annotations
(`Expr.equal`). -/
def sameTheorem : ConstantInfo → ConstantInfo → Bool
  | .thmInfo t, .thmInfo p =>
    t.name == p.name && t.levelParams == p.levelParams && t.type.equal p.type &&
      t.value.equal p.value && t.all == p.all
  | _, _ => false

/-- What the replay of a module checks: each of `names`, the module's constant names, with the
constant at the same place in `constants`, keyed as both programs key them, except a theorem that
`env`, the environment of the module's imports, has the same (`sameTheorem`). That one was checked
where it was declared, and an importer loads one of two equal copies. Any other constant whose
name `env` has is the error, with that name. -/
def toReplay (env : Kernel.Environment) (names : Array Name) (constants : Array ConstantInfo) :
    Except Name (Std.HashMap Name ConstantInfo) := do
  let mut replayed := {}
  for n in names, ci in constants do
    match env.find? n with
    | none => replayed := replayed.insert n ci
    | some prev => unless sameTheorem ci prev do throw n
  return replayed

/-- The kernel's error for a declaration whose name the environment already has
(`Kernel.Exception.alreadyDeclared`, `Lean/Message.lean`), as Lean prints it. It is written out
here: Lean's pretty printer needs extension state that a replay's environment does not have. -/
def alreadyDeclared (n : Name) : String :=
  s!"(kernel) constant has already been declared '{n}'"

end QedModules
