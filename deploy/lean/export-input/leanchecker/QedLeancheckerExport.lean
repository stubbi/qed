import Lean.Replay
import Lean.Util.FoldConsts
import Lean.Util.Path
import Lean.Util.ReplaceExpr
import QedModules
import QedLeancheckerForm

open Lean QedLeancheckerForm

/-!
# `qed-leanchecker-export`: the export input of the counted kernel `lean-4.33.1`

ADR 0056, decision 5. The program reads one kernel input (`qed.kernel-input/v1`,
`deploy/lean/export-input/README.md`) from standard input and adds what it reads to the environment
of the input's library imports, with Lean's own kernel:

1. the library part: `finalizeImport` of exactly the closure of the input's `imports`, read from the
   pinned library image on `LEAN_PATH` and taken as given (ADR 0058);
2. each `entries` unit in order: every inductive block through `Lean.Environment.replay`, which
   sends it to the kernel and compares each constructor and recursor the kernel generated with the
   unit's (rule 3); every other declaration without a check, since an entry counts only where every
   counted kernel accepted it (decision 6), and only if every constant it uses is in the
   environment already; a theorem marked as a copy is left out where the environment holds the
   same theorem (`QedModules.sameTheorem`);
3. each `submission` unit in order through `Lean.Environment.replay`: every declaration to the
   kernel. A submission is one unit per registry entry it would give, in the bytes the registry
   stores, so that the lines a later import adds without a check are lines both kernels checked.

Before it adds a unit it rejects the input if the environment already holds one of the unit's
names (rule 4), and after it has added a unit unless every constant the unit declares is in the
environment, and unless its writer, given the constants the environment now holds under the unit's
names, writes the unit's lines byte for byte (rule 1). After the last unit it rejects the input
unless the constants the environment gained are exactly the units' constants.

    qed-leanchecker-export                     # a cold slot and the one-shot step command
    qed-leanchecker-export --pool MODULE...    # a pool's slot: the closure is finalized first
    qed-leanchecker-export --generic MODULE... # a generic slot: module files read first
    qed-leanchecker-export --rewrite           # read and write back, for the differential tests

Every mode but `--rewrite` prints `ready` once it may be given its input, then reads standard input
to its end. Exit codes, which `qed-verify`'s `kernel_export` reads:

- 0: every declaration was accepted and every rule held, and it printed `checked N declarations`;
- 40 (`exitRejected`): the kernel or a rule rejected the input, and it printed
  `qed-leanchecker-export found a problem in` and where. Lean itself never exits with 40: an
  exception nothing catches exits with 1, a panic (with `LEAN_ABORT_ON_PANIC=1`) with a signal;
- 41 (`exitMalformed`): the input is malformed, names another closure than a pool's, or its
  closure lacks `Init.Prelude`;
- 43 (`exitFault`): after `ready`, the input could not be read or its imports not loaded (a
  module missing from `LEAN_PATH`, a broken module file): a fault of the run, no verdict;
- 64 (`exitUsage`): the arguments are not a mode.
-/

def exitRejected : UInt32 := 40
def exitMalformed : UInt32 := 41
def exitFault : UInt32 := 43
def exitUsage : UInt32 := 64

/-- The names stage 2 of `env`'s constant map holds: every constant added after the import, which
`finalizeImport` puts in stage 1 (`SMap.fromHashMap … false`). Read once, after the last unit. -/
def addedNames (env : Kernel.Environment) : Std.HashSet Name :=
  env.constants.foldStage2 (fun s n _ => s.insert n) {}

def kernelError (ex : Kernel.Exception) : IO α := do
  throw <| IO.userError (← (ex.toMessageData {}).toString)

/-- The declaration line `d` with the constants `env` holds under its names, for rule 1. A block's
constructors and recursors are the ones the environment's inductive types name. -/
def fromEnv (env : Kernel.Environment) (d : Decl) : Except String Decl := do
  let get (n : Name) : Except String ConstantInfo :=
    match env.find? n with
    | some ci => pure ci
    | none => throw s!"{n} is not in the environment after its unit was added"
  match d with
  | .defn v => match ← get v.name with
    | .defnInfo w => pure (.defn w)
    | _ => throw s!"{v.name} is no definition in the environment"
  | .thm v => match ← get v.name with
    | .thmInfo w => pure (.thm w)
    | _ => throw s!"{v.name} is no theorem in the environment"
  | .opaq v => match ← get v.name with
    | .opaqueInfo w => pure (.opaq w)
    | _ => throw s!"{v.name} is no opaque constant in the environment"
  | .block ts _ _ =>
    let types ← ts.mapM fun t => do
      match ← get t.name with
      | .inductInfo w => pure w
      | _ => throw s!"{t.name} is no inductive type in the environment"
    let ctorNames := types.foldl (fun acc t => acc ++ t.ctors.toArray) #[]
    let ctors ← ctorNames.mapM fun c => do
      match ← get c with
      | .ctorInfo w => pure w
      | _ => throw s!"{c} is no constructor in the environment"
    let recs ← (recNames types).mapM fun r => do
      match ← get r with
      | .recInfo w => pure w
      | _ => throw s!"{r} is no recursor in the environment"
    pure (.block types ctors recs)

/-- `e` as the canonical form holds it: without metadata, and every `let` dependent
(`lean4export` writes no `nondep`). A library constant may have either; the kernel reads neither. -/
partial def canonicalExpr (e : Expr) : Expr :=
  e.replace fun e => match e with
    | .mdata _ b => some (canonicalExpr b)
    | .letE n t v b _ => some (.letE n (canonicalExpr t) (canonicalExpr v) (canonicalExpr b) false)
    | _ => none

/-- Whether the theorem `ci` of an entry marked as a copy is `prev`, the theorem the environment
holds under its name: the same universe parameters, `all`, type and value, compared as the
canonical form holds them (`QedModules.sameTheorem` compares them as a compiled module holds
them, metadata included). -/
def sameCopy : ConstantInfo → ConstantInfo → Bool
  | .thmInfo t, .thmInfo p =>
    t.name == p.name && t.levelParams == p.levelParams && t.all == p.all &&
      t.type.equal (canonicalExpr p.type) && t.value.equal (canonicalExpr p.value)
  | _, _ => false

/-- The constants `d` uses, in its types and values. -/
def usedBy (d : Decl) : Array Name :=
  d.constants.foldl (init := #[]) fun acc ci =>
    acc ++ (#[ci.type] ++ (ci.value? (allowOpaque := true)).toArray).flatMap (·.getUsedConstants)

/-- An entry's declaration enters without a check, so nothing else looks its constants up: each
must be in the environment already, or a later unit could give it a meaning of its own. The kernel
checks a block, and every constant it uses. -/
def usesOnlyHeld (env : Kernel.Environment) (k : Nat) : Decl → IO Unit
  | .block .. => pure ()
  | d => do
    for n in usedBy d do
      unless (env.find? n).isSome do
        throw <| IO.userError s!"unit {k}: {d.name} uses {n}, which the environment does not hold"

def replayed (env : Kernel.Environment) (cs : Array ConstantInfo) : IO Kernel.Environment := do
  let mut m : Std.HashMap Name ConstantInfo := {}
  for ci in cs do m := m.insert ci.name ci
  return (← (Environment.ofKernelEnv env).replay m).toKernelEnv

/-- Add unit `k` of the input to `env` under rules 1, 3 and 4. Returns the environment and the
names of the constants the unit added. -/
def addUnit (env : Kernel.Environment) (k : Nat) (p : Part) (decls : Array Decl) :
    IO (Kernel.Environment × Array Name) := do
  let submission := p.kind == "submission"
  if submission && !p.copies.isEmpty then
    throw <| IO.userError "the submission marks a copy, which only an entry may be"
  let mut seen : Std.HashSet Name := {}
  for d in decls do
    for ci in d.constants do
      if seen.contains ci.name then throw <| IO.userError s!"unit {k} declares {ci.name} twice"
      seen := seen.insert ci.name
  for c in p.copies do
    unless decls[c]? matches some (.thm _) do
      throw <| IO.userError s!"unit {k}: copy {c} is not a theorem line of the unit"
  -- Rule 4, and the copies the environment holds the same.
  let mut keep : Array Decl := #[]
  let mut left : Std.HashSet Nat := {}
  let mut i := 0
  for d in decls do
    let isCopy := p.copies.contains i
    i := i + 1
    if isCopy then
      if let some prev := env.find? d.name then
        if sameCopy d.constants[0]! prev then
          left := left.insert (i - 1)
          continue
    for ci in d.constants do
      if (env.find? ci.name).isSome then
        throw <| IO.userError s!"while adding declaration '{ci.name}':\n{QedModules.alreadyDeclared ci.name}"
    keep := keep.push d
  let mut env := env
  if submission then
    env ← replayed env (keep.foldl (fun acc d => acc ++ d.constants) #[])
  else
    for d in keep do
      usesOnlyHeld env k d
      match d with
      | .block .. => env ← replayed env d.constants
      | .defn v => env ← match env.addDeclWithoutChecking (.defnDecl v) with
        | .ok e => pure e
        | .error ex => kernelError ex
      | .thm v => env ← match env.addDeclWithoutChecking (.thmDecl v) with
        | .ok e => pure e
        | .error ex => kernelError ex
      | .opaq v => env ← match env.addDeclWithoutChecking (.opaqueDecl v) with
        | .ok e => pure e
        | .error ex => kernelError ex
  -- Every constant the unit keeps is in the environment now. That the environment gained no other
  -- constant is checked once, after the last unit.
  let mut names : Array Name := #[]
  for d in keep do
    for ci in d.constants do
      unless (env.find? ci.name).isSome do
        throw <| IO.userError s!"unit {k}: the environment lacks {ci.name}, which the unit declares"
      names := names.push ci.name
  -- Rule 1.
  -- A copy left out is written as the unit has it: the environment's theorem is the same up to
  -- metadata, which the canonical form does not have.
  let mut fromEnvDecls : Array (Except String Decl) := #[]
  i := 0
  for d in decls do
    fromEnvDecls := fromEnvDecls.push (if left.contains i then pure d else fromEnv env d)
    i := i + 1
  let written ← match fromEnvDecls.mapM id >>= write with
    | .ok w => pure w
    | .error e => throw <| IO.userError s!"unit {k}: rule 1: {e}"
  unless written == p.lines do
    let mut j := 0
    while written[j]? == p.lines[j]? do j := j + 1
    throw <| IO.userError s!"unit {k}: rule 1: line {j + 1} reads back as {written[j]?.getD "nothing"}, where the input has {p.lines[j]?.getD "nothing"}"
  return (env, names)

def readStdin : IO ByteArray := do
  (← IO.getStdin).readBinToEnd

def sameModules (a b : Array Name) : Bool :=
  let sa : Std.HashSet Name := a.foldl (·.insert ·) {}
  let sb : Std.HashSet Name := b.foldl (·.insert ·) {}
  sa.size == sb.size && sa.toList.all sb.contains

/-- `--rewrite`: each unit read and written back with no environment, for the differential tests
of the two export inputs' readers and writers. -/
def rewrite : IO UInt32 := do
  match splitLines (← readStdin) >>= readInput with
  | .error e => IO.eprintln s!"qed-leanchecker-export: {e}"; return exitMalformed
  | .ok input =>
    let mut out := #[headerLine input.imports input.parts.size]
    for p in input.parts do
      match read p.lines >>= write with
      | .error e => IO.eprintln s!"qed-leanchecker-export: {e}"; return exitMalformed
      | .ok w =>
        out := out.push (partLine p.kind p.copies w.size) ++ w
    let stdout ← IO.getStdout
    for l in out do stdout.putStrLn l
    return 0

unsafe def check (mode : String) (mods : List String) : IO UInt32 := do
  let roots : Array Import := (mods.map fun m => ({ module := m.toName } : Import)).toArray
  let imports ← QedModules.Imports.new
  let moduleNames := qed_private% Lean.Environment Lean.ImportState.moduleNames
  let mut pool : Option (Environment × Array Name) := none
  if mode == "pool" then
    let s ← imports.state roots
    pool := some (← finalizeImport s roots {} 0 false false (isModule := true), moduleNames s)
  else if mode == "generic" then
    discard <| imports.state roots
  IO.println "ready"
  (← IO.getStdout).flush
  -- From here a failure that is not the kernel's verdict exits with `exitFault`, never with
  -- `exitRejected`: an infrastructure fault must not read as the rejection of a valid proof.
  let bytes ← match ← readStdin.toBaseIO with
    | .ok b => pure b
    | .error e => IO.eprintln s!"qed-leanchecker-export could not read its input: {e}"; return exitFault
  let input ← match splitLines bytes >>= readInput with
    | .ok i => pure i
    | .error e => IO.eprintln s!"qed-leanchecker-export: the input is malformed: {e}"; return exitMalformed
  let mut units : Array (Array Decl) := #[]
  let mut k := 0
  for p in input.parts do
    k := k + 1
    match read p.lines with
    | .ok ds => units := units.push ds
    | .error e => IO.eprintln s!"qed-leanchecker-export: unit {k} is malformed: {e}"; return exitMalformed
  let reqImports := input.imports.map ({ module := · } : Name → Import)
  let s ← match ← (imports.state reqImports).toBaseIO with
    | .ok s => pure s
    | .error e => IO.eprintln s!"qed-leanchecker-export could not load the input's imports: {e}"; return exitFault
  -- Without Init.Prelude the environment lacks the constants every declaration builds on, and
  -- rule 4 could not stop a unit from declaring them.
  unless (moduleNames s).contains `Init.Prelude do
    IO.eprintln "qed-leanchecker-export: the input's library closure does not hold Init.Prelude"
    return exitMalformed
  let env ← match pool with
    | some (env, closure) =>
      unless sameModules closure (moduleNames s) do
        IO.eprintln "qed-leanchecker-export: the input's library closure is not the pool's"
        return exitMalformed
      pure env
    | none =>
      match ← (finalizeImport s reqImports {} 0 false false (isModule := true)).toBaseIO with
      | .ok env => pure env
      | .error e => IO.eprintln s!"qed-leanchecker-export could not finalize the import: {e}"; return exitFault
  let mut kenv := env.toKernelEnv
  let mut declared : Std.HashSet Name := {}
  k := 0
  for p in input.parts, ds in units do
    k := k + 1
    match ← (addUnit kenv k p ds).toBaseIO with
    | .ok (e, names) =>
      kenv := e
      for n in names do declared := declared.insert n
    | .error e =>
      IO.eprintln s!"qed-leanchecker-export found a problem in unit {k}:\n{e}"
      return exitRejected
  -- The environment gained exactly the units' constants: no constant the kernel generated is
  -- missing from the units' lines.
  let gained := addedNames kenv
  for n in gained do
    unless declared.contains n do
      IO.eprintln s!"qed-leanchecker-export found a problem in the input:\nthe kernel added {n}, which no unit declares"
      return exitRejected
  unless gained.size == declared.size do
    IO.eprintln "qed-leanchecker-export found a problem in the input:\nthe environment lacks a constant a unit declares"
    return exitRejected
  IO.println s!"checked {declared.size} declarations"
  return 0

unsafe def main (args : List String) : IO UInt32 := do
  initSearchPath (← findSysroot)
  match args with
  | ["--rewrite"] => rewrite
  | [] => check "cold" []
  | "--pool" :: mods@(_ :: _) => check "pool" mods
  | "--generic" :: mods@(_ :: _) => check "generic" mods
  | _ =>
    IO.eprintln "usage: qed-leanchecker-export [--pool MODULE... | --generic MODULE... | --rewrite]"
    return exitUsage
