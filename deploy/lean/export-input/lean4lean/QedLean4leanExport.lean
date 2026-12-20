import Lean4Lean.Replay
import Lean.Util.ReplaceExpr
import QedModules
import QedLean4leanForm

open Lean QedLean4leanForm

/-!
# `qed-lean4lean-export`: the export input of the counted kernel `lean4lean-4.33.1`

ADR 0056, decision 5. The program reads one kernel input (`qed.kernel-input/v1`,
deploy/lean/export-input/README.md) from standard input with `QedLean4leanForm`, which shares no
code with the export input of `lean-4.33.1`, and adds what it reads to the environment of the
input's library imports with lean4lean's kernel:

1. the library part: lean4lean's `finalizeImport` of exactly the closure of the input's
   `imports`, read from the pinned library image on `LEAN_PATH` and taken as given (ADR 0058);
2. each `entries` unit in order: every inductive block through `Lean4Lean.Replay.replay`, which
   sends it to the kernel and compares each constructor and recursor the kernel generated with the
   unit's (rule 3); every other declaration through `Lean4Lean.addDecl` without a check; a theorem
   marked as a copy is left out where the environment holds the same theorem;
3. the `submission` unit through `Lean4Lean.Replay.replay`: every declaration to the kernel.

Before it adds a unit it exits non-zero if the environment already holds one of the unit's names
(rule 4), and after it has added a unit it exits non-zero unless the constants the environment
gained are exactly the unit's, and unless its writer, given the constants the environment now holds
under the unit's names, writes the unit's lines byte for byte (rule 1).

    qed-lean4lean-export [--config:FIELD=N]...                     # a cold slot, the one-shot step
    qed-lean4lean-export [--config:FIELD=N]... --pool MODULE...    # a pool's slot
    qed-lean4lean-export [--config:FIELD=N]... --generic MODULE... # a generic slot
    qed-lean4lean-export --rewrite                                 # read and write back

`--config:FIELD=N` sets a field of lean4lean's `FuelConfig`, as `lean4lean --config:FIELD=N` does.
Exit codes and output are those of `qed-leanchecker-export`.
-/

/-- The constants added after the import: `finalizeImport` puts the import in stage 1. -/
def gained (env : Kernel.Environment) : Std.HashSet Name :=
  env.constants.foldStage2 (fun s n _ => s.insert n) {}

/-- `e` without metadata and with every `let` dependent, as the canonical form holds it. -/
partial def plain (e : Expr) : Expr :=
  e.replace fun e => match e with
    | .mdata _ b => some (plain b)
    | .letE n t v b _ => some (.letE n (plain t) (plain v) (plain b) false)
    | _ => none

/-- Whether `ci`, a theorem of an entry marked as a copy, is `prev`, the theorem the environment
holds: the same name, universe parameters, `all`, type and value as the canonical form holds them. -/
def sameAsHeld : ConstantInfo → ConstantInfo → Bool
  | .thmInfo t, .thmInfo p =>
    t.name == p.name && t.levelParams == p.levelParams && t.all == p.all &&
      t.type.equal (plain p.type) && t.value.equal (plain p.value)
  | _, _ => false

/-- The declaration line `it` with what `env` holds under its names. -/
def held (env : Kernel.Environment) (it : Item) : Except String Item := do
  let find (n : Name) : Except String ConstantInfo :=
    match env.find? n with
    | some ci => .ok ci
    | none => .error s!"{n} is not in the environment after its unit"
  match it with
  | .defn v => match ← find v.name with
    | .defnInfo w => return .defn w
    | _ => throw s!"{v.name} is not a definition in the environment"
  | .thm v => match ← find v.name with
    | .thmInfo w => return .thm w
    | _ => throw s!"{v.name} is not a theorem in the environment"
  | .opaq v => match ← find v.name with
    | .opaqueInfo w => return .opaq w
    | _ => throw s!"{v.name} is not an opaque constant in the environment"
  | .block ts _ _ =>
    let mut types : Array InductiveVal := #[]
    for t in ts do
      match ← find t.name with
      | .inductInfo w => types := types.push w
      | _ => throw s!"{t.name} is not an inductive type in the environment"
    let mut ctors : Array ConstructorVal := #[]
    for t in types do
      for c in t.ctors do
        match ← find c with
        | .ctorInfo w => ctors := ctors.push w
        | _ => throw s!"{c} is not a constructor in the environment"
    let mut recs : Array RecursorVal := #[]
    for r in blockRecursors types do
      match ← find r with
      | .recInfo w => recs := recs.push w
      | _ => throw s!"{r} is not a recursor in the environment"
    return .block types ctors recs

/-- The kernel's error, printed as `Lean4Lean.Replay.throwKernelException` prints it: with an
empty environment, as the environment checked has no extension state for the pretty printer. -/
def kernelFailure (ex : Kernel.Exception) : IO α := do
  let env ← mkEmptyEnvironment
  let ex ← ex.mapEnvM fun _ => return env.toKernelEnv
  throw <| IO.userError (← (ex.toMessageData {}).toString)

/-- Add `d` to `env` without a check: an entry that every counted kernel accepted (decision 6). -/
def addUnchecked (env : Kernel.Environment) (d : Declaration) : IO Kernel.Environment :=
  match Lean4Lean.addDecl env d (check := false) with
  | .ok e => pure e
  | .error ex => kernelFailure ex

/-- Send `cs` to lean4lean's kernel through its replay, which checks every constant it is given
and compares the constructors and recursors it generates with the given ones. -/
def toKernel (fuel : Lean4Lean.FuelConfig) (env : Kernel.Environment) (cs : Array ConstantInfo) :
    IO Kernel.Environment := do
  let mut newConstants : Std.HashMap Name ConstantInfo := {}
  for ci in cs do newConstants := newConstants.insert ci.name ci
  return (← Lean4Lean.Replay.replay { newConstants, checkQuot := false, fuel } env).2

/-- Add unit `k` under rules 1, 3 and 4; the environment and the count of constants added. -/
def addUnit (fuel : Lean4Lean.FuelConfig) (env : Kernel.Environment) (k : Nat) (u : Unit')
    (items : Array Item) : IO (Kernel.Environment × Nat) := do
  let isSubmission := u.kind == "submission"
  if isSubmission && u.copies.size > 0 then
    throw <| IO.userError "the submission marks a copy; only an entry may"
  let mut names : Std.HashSet Name := {}
  for it in items do
    for ci in it.constants do
      if names.contains ci.name then throw <| IO.userError s!"unit {k} declares {ci.name} twice"
      names := names.insert ci.name
  for c in u.copies do
    match items[c]? with
    | some (.thm _) => pure ()
    | _ => throw <| IO.userError s!"unit {k}: copy {c} is not a theorem line of the unit"
  let mut toAdd : Array Item := #[]
  let mut leftOut : Array Nat := #[]
  for i in List.range items.size do
    let it := items[i]!
    if u.copies.contains i then
      if let some prev := env.find? it.name then
        if sameAsHeld it.constants[0]! prev then
          leftOut := leftOut.push i
          continue
    for ci in it.constants do
      if (env.find? ci.name).isSome then
        throw <| IO.userError s!"while adding declaration '{ci.name}':\n{QedModules.alreadyDeclared ci.name}"
    toAdd := toAdd.push it
  let before := gained env
  let mut env := env
  if isSubmission then
    env ← toKernel fuel env (toAdd.foldl (fun acc it => acc ++ it.constants) #[])
  else
    for it in toAdd do
      match it with
      | .block .. => env ← toKernel fuel env it.constants
      | .defn v => env ← addUnchecked env (.defnDecl v)
      | .thm v => env ← addUnchecked env (.thmDecl v)
      | .opaq v => env ← addUnchecked env (.opaqueDecl v)
  -- Exactly the unit's constants: the kernel added no constant the unit leaves out.
  let after := gained env
  let mut expected := before
  let mut count := 0
  for it in toAdd do
    for ci in it.constants do
      expected := expected.insert ci.name
      count := count + 1
  for n in after do
    unless expected.contains n do
      throw <| IO.userError s!"unit {k}: the kernel added {n}, which the unit does not declare"
  unless after.size == expected.size do
    throw <| IO.userError s!"unit {k}: a constant the unit declares is not in the environment"
  -- Rule 1. A copy left out is written as the unit has it.
  let mut back : Array Item := #[]
  for i in List.range items.size do
    let it := items[i]!
    if leftOut.contains i then back := back.push it
    else match held env it with
      | .ok h => back := back.push h
      | .error e => throw <| IO.userError s!"unit {k}: rule 1: {e}"
  let written ← match writeUnit back with
    | .ok w => pure w
    | .error e => throw <| IO.userError s!"unit {k}: rule 1: {e}"
  unless written == u.lines do
    let mut j := 0
    while j < written.size && j < u.lines.size && written[j]! == u.lines[j]! do j := j + 1
    throw <| IO.userError s!"unit {k}: rule 1: line {j + 1} reads back as {written[j]?.getD "nothing"}, where the input has {u.lines[j]?.getD "nothing"}"
  return (env, count)

def stdinBytes : IO ByteArray := do
  (← IO.getStdin).readBinToEnd

def rewrite : IO UInt32 := do
  match splitInput (← stdinBytes) 0 0 #[] >>= readInput with
  | .error e => IO.eprintln s!"qed-lean4lean-export: {e}"; return 2
  | .ok input =>
    let out ← IO.getStdout
    out.putStrLn (inputHeader input.imports input.units.size)
    for u in input.units do
      match readUnit u.lines >>= writeUnit with
      | .error e => IO.eprintln s!"qed-lean4lean-export: {e}"; return 2
      | .ok w =>
        out.putStrLn (unitHeader u.kind u.copies w.size)
        for l in w do out.putStrLn l
    return 0

def sameSet (a b : Array Name) : Bool :=
  let sa : Std.HashSet Name := a.foldl (·.insert ·) {}
  let sb : Std.HashSet Name := b.foldl (·.insert ·) {}
  a.all sb.contains && b.all sa.contains

def kernelEnv (s : ImportState) (imports : Array Import) : IO Kernel.Environment := do
  match Lean.Kernel.Environment.finalizeImport s imports `_qed_export 0 with
  | .ok env => pure env
  | .error e => throw <| IO.userError (← (e.toMessageData {}).toString)

unsafe def check (fuel : Lean4Lean.FuelConfig) (mode : String) (mods : List String) : IO UInt32 := do
  let roots : Array Import := (mods.map fun m => ({ module := m.toName } : Import)).toArray
  let imports ← QedModules.Imports.new
  let moduleNames := qed_private% Lean.Environment Lean.ImportState.moduleNames
  let mut pool : Option (Kernel.Environment × Array Name) := none
  if mode == "pool" then
    let s ← imports.state roots
    pool := some (← kernelEnv s roots, moduleNames s)
  else if mode == "generic" then
    discard <| imports.state roots
  IO.println "ready"
  (← IO.getStdout).flush
  let input ← match splitInput (← stdinBytes) 0 0 #[] >>= readInput with
    | .ok i => pure i
    | .error e => IO.eprintln s!"qed-lean4lean-export: the input is malformed: {e}"; return 2
  let mut parsed : Array (Array Item) := #[]
  for u in input.units do
    match readUnit u.lines with
    | .ok items => parsed := parsed.push items
    | .error e => IO.eprintln s!"qed-lean4lean-export: unit {parsed.size + 1} is malformed: {e}"; return 2
  let wanted := input.imports.map ({ module := · } : Name → Import)
  let s ← imports.state wanted
  let env ← match pool with
    | some (env, closure) =>
      unless sameSet closure (moduleNames s) do
        IO.eprintln "qed-lean4lean-export: the input's library closure is not the pool's"
        return 2
      pure env
    | none =>
      -- finalizeImport reports missing module data through the same exception
      -- constructor as conflicting imports. Missing data gives no verdict.
      match Lean.Kernel.Environment.finalizeImport s wanted `_qed_export 0 with
      | .ok env => pure env
      | .error e =>
        if let .other msg := e then
          if msg.startsWith "import " && (msg.splitOn " failed, environment already contains '").length > 1 then
            IO.eprintln msg
            return 10
        throw <| IO.userError (← (e.toMessageData {}).toString)
  let mut env := env
  let mut count := 0
  let mut k := 0
  for u in input.units, items in parsed do
    k := k + 1
    match ← (addUnit fuel env k u items).toBaseIO with
    | .ok (e, n) => env := e; count := count + n
    | .error e =>
      IO.eprintln s!"qed-lean4lean-export found a problem in unit {k}:\n{e}"
      return 10
  IO.println s!"checked {count} declarations"
  return 0

/-- `--config:FIELD=N` for a field of `Lean4Lean.FuelConfig`. -/
def setFuel (fuel : Lean4Lean.FuelConfig) (flag : String) : Except String Lean4Lean.FuelConfig := do
  match flag.splitOn "=" with
  | [key, value] =>
    let some n := value.toNat? | throw s!"{flag}: {value} is not a natural number"
    if key == "--config:whnf" then return { fuel with whnf := n }
    else if key == "--config:whnfEager" then return { fuel with whnfEager := n }
    else if key == "--config:lazyDelta" then return { fuel with lazyDelta := n }
    else if key == "--config:etaExpand" then return { fuel with etaExpand := n }
    else if key == "--config:recDepth" then return { fuel with recDepth := n }
    else if key == "--config:inductiveFuel" then return { fuel with inductiveFuel := n }
    else if key == "--config:natMaxSize" then return { fuel with natMaxSize := n }
    else throw s!"{flag}: no such fuel field"
  | _ => throw s!"{flag} is not --config:FIELD=N"

unsafe def main (args : List String) : IO UInt32 := do
  initSearchPath (← findSysroot)
  let (configs, rest) := args.partition (·.startsWith "--config:")
  let mut fuel : Lean4Lean.FuelConfig := {}
  for c in configs do
    match setFuel fuel c with
    | .ok f => fuel := f
    | .error e => IO.eprintln s!"qed-lean4lean-export: {e}"; return 2
  match rest with
  | ["--rewrite"] => rewrite
  | [] => check fuel "cold" []
  | "--pool" :: mods@(_ :: _) => check fuel "pool" mods
  | "--generic" :: mods@(_ :: _) => check fuel "generic" mods
  | _ =>
    IO.eprintln "usage: qed-lean4lean-export [--config:FIELD=N]... [--pool MODULE... | --generic MODULE... | --rewrite]"
    return 2
