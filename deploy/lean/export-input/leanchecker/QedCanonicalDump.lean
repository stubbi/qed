import Lean.Data.Json
import Lean.Environment
import Lean.Util.Path
import Lean.Util.ReplaceExpr
import Lean.Util.FoldConsts
import QedLeancheckerForm

open Lean QedLeancheckerForm

/-!
# `qed-canonical-dump`: kernel inputs from compiled modules, for the export inputs' tests

Test tooling only; no verdict reads it. Until the reader's delta mode (ADR 0056, Work 3) writes the
canonical form, the tests of the export inputs (`export-verdicts.sh`) need kernel inputs, and this
program writes them from modules compiled from `deploy/lean/replay/fixtures` and
`deploy/lean/export-input/fixtures`. It writes them with `qed-leanchecker-export`'s writer, so
`qed-leanchecker-export`'s rule 1 holds of them by construction; `qed-lean4lean-export` reads and
writes them with code of its own.

    qed-canonical-dump SUBMISSION [ENTRY...] [--copy NAME]... [--leave-out NAME]...
                       [--leave-out-unsafe-rec] [--forge-rec NAME] [--forge-ctor NAME] [--split]
                       [--entries-from FILE]
    qed-canonical-dump --mutants SEED COUNT DIR < INPUT

The first form writes one kernel input to standard output. The submission is the module
`SUBMISSION`'s constants; each `ENTRY` module is one `entries` unit before it, in the order given.
Each unit's declarations come in the canonical form's order (`canonicalOrder`). With `--split`
the submission is one `submission` unit for each of its declarations, in that order, as the
registry stores a submission's entries. With `--entries-from FILE` the submission's units are instead
the `lines` of each entry of `FILE`, the reader's entries (`qed-verify read-delta --entries-out`),
copied as they are: `reader-parity.sh` compares that input with the `--split` one.
The input's imports are the imports of those modules that are not entries, in order, each once.
Every expression loses its metadata and every `let` is written as dependent, as `lean4export`
writes them. `--copy` marks a theorem of an entry unit as a copy; `--leave-out` leaves a constant
out, as the reader leaves out a theorem the closure holds the same (decision 2), and
`--leave-out-unsafe-rec` every `_unsafe_rec` definition, which Lean 4.33.1 adds next to each
recursive definition and the kernel inputs leave out (README.md); `--forge-rec`
swaps the right-hand sides of a recursor's first two rules, and `--forge-ctor` adds one to a
constructor's field count, so that the line differs from the one the kernel generates (rule 3).

The second form reads a kernel input and writes `COUNT` mutants of its last unit to `DIR`, one
change each, for the differential tests of the two readers.
-/

partial def strip (e : Expr) : Expr :=
  e.replace fun e => match e with
    | .mdata _ b => some (strip b)
    | .letE n t v b _ => some (.letE n (strip t) (strip v) (strip b) false)
    | _ => none

/-- The constants of module `mod`'s most private part, as `qed-lean4lean` reads them. -/
def moduleConstants (mod : Name) : IO (Array Import × Array ConstantInfo) := do
  let mFile ← findOLean mod
  unless (← mFile.pathExists) do throw <| IO.userError s!"object file '{mFile}' of module {mod} does not exist"
  let mut fnames := #[mFile]
  let sFile := OLeanLevel.server.adjustFileName mFile
  if (← sFile.pathExists) then
    fnames := fnames.push sFile
    let pFile := OLeanLevel.private.adjustFileName mFile
    if (← pFile.pathExists) then
      fnames := fnames.push pFile
  let parts ← readModuleDataParts fnames
  let some (data, _) := parts[parts.size - 1]? | throw <| IO.userError s!"{mod} has no module data"
  return (data.imports, data.constants)

structure DumpOptions where
  copies : Array Name := #[]
  leaveOut : Array Name := #[]
  forgeRec : Option Name := none
  forgeCtor : Option Name := none
  leaveOutUnsafeRec : Bool := false
  split : Bool := false
  entriesFrom : Option System.FilePath := none

def declsOf (o : DumpOptions) (consts : Array ConstantInfo) : Except String (Array Decl × Array Nat) := do
  let mut map : Std.HashMap Name ConstantInfo := {}
  for ci in consts do map := map.insert ci.name ci
  let mut out : Array Decl := #[]
  let mut copies : Array Nat := #[]
  let mut done : Std.HashSet Name := {}
  for ci in consts do
    if done.contains ci.name || o.leaveOut.contains ci.name then continue
    if o.leaveOutUnsafeRec && ci.name.isStr && ci.name.getString! == "_unsafe_rec" then continue
    let c := { name := ci.name, levelParams := ci.levelParams, type := strip ci.type : ConstantVal }
    match ci with
    | .defnInfo v => out := out.push (.defn { v with toConstantVal := c, value := strip v.value })
    | .thmInfo v =>
      if o.copies.contains v.name then copies := copies.push out.size
      out := out.push (.thm { v with toConstantVal := c, value := strip v.value })
    | .opaqueInfo v => out := out.push (.opaq { v with toConstantVal := c, value := strip v.value })
    | .inductInfo v =>
      let mut types : Array InductiveVal := #[]
      for n in v.all do
        match map[n]? with
        | some (.inductInfo t) => types := types.push { t with type := strip t.type }
        | _ => throw s!"{n} of {v.name}'s block is not in the module"
      let mut ctors : Array ConstructorVal := #[]
      for t in types do
        for n in t.ctors do
          match map[n]? with
          | some (.ctorInfo cv) =>
            let cv := { cv with type := strip cv.type }
            ctors := ctors.push (if o.forgeCtor == some n then { cv with numFields := cv.numFields + 1 } else cv)
          | _ => throw s!"constructor {n} is not in the module"
      let mut recs : Array RecursorVal := #[]
      for n in recNames types do
        match map[n]? with
        | some (.recInfo r) =>
          let rules := r.rules.map fun rule => { rule with rhs := strip rule.rhs }
          let rules := match o.forgeRec == some n, rules with
            | true, a :: b :: rest => { a with rhs := b.rhs } :: { b with rhs := a.rhs } :: rest
            | _, rules => rules
          recs := recs.push { r with type := strip r.type, rules }
        | _ => throw s!"recursor {n} is not in the module"
      for t in types do done := done.insert t.name
      out := out.push (.block types ctors recs)
    | .ctorInfo _ | .recInfo _ => pure ()
    | .axiomInfo _ | .quotInfo _ => throw s!"{ci.name} is an axiom or a quotient, which the canonical form does not have"
  return (out, copies)

/-- `ds` in the canonical form's order (docs/export-format.md): each declaration after every
declaration of the unit it uses, and of those that are ready the least name first. A module's
constants come in the order of its environment's map, which is not that order. -/
def canonicalOrder (ds : Array Decl) : Array Decl := Id.run do
  let mut owner : Std.HashMap Name Nat := {}
  for i in List.range ds.size do
    for ci in ds[i]!.constants do owner := owner.insert ci.name i
  let deps : Array (Array Nat) := ds.mapIdx fun i d => Id.run do
    let mut out : Array Nat := #[]
    for ci in d.constants do
      let exprs := #[ci.type] ++ (ci.value? (allowOpaque := true)).toArray ++ (match ci with
        | .recInfo r => r.rules.toArray.map (·.rhs)
        | _ => #[])
      for n in exprs.flatMap (·.getUsedConstants) do
        if let some j := owner[n]? then
          if j != i && !out.contains j then out := out.push j
    return out
  let mut done : Array Bool := Array.replicate ds.size false
  let mut out : Array Decl := #[]
  for _ in List.range ds.size do
    let mut pick : Option Nat := none
    for i in List.range ds.size do
      if done[i]! || !(deps[i]!.all (done[·]!)) then continue
      match pick with
      | some j => if Name.lt ds[i]!.name ds[j]!.name then pick := some i
      | none => pick := some i
    match pick with
    | some i =>
      done := done.set! i true
      out := out.push ds[i]!
    | none => return out ++ (List.range ds.size |>.filter (!done[·]!) |>.map (ds[·]!)).toArray
  return out

def dump (sub : Name) (entries : Array Name) (o : DumpOptions) : IO UInt32 := do
  let mut imports : Array Name := #[]
  let mut units : Array (String × Array Nat × Array String) := #[]
  for m in entries.push sub do
    let (imps, consts) ← moduleConstants m
    for i in imps do
      unless entries.contains i.module || imports.contains i.module do imports := imports.push i.module
    if let (true, some f) := (m == sub, o.entriesFrom) then
      for l in (← IO.FS.lines f) do
        if l.isEmpty then continue
        let text ← IO.ofExcept <| (Json.parse l) >>= fun j => (j.getObjValD "entry").getObjValAs? String "lines"
        let ls := (text.splitOn "\n").toArray
        units := units.push ("submission", #[], if ls.back? == some "" then ls.pop else ls)
      continue
    let (decls, _) ← IO.ofExcept (declsOf o consts)
    let decls := canonicalOrder decls
    let copies := (List.range decls.size).toArray.filter fun i => match decls[i]! with
      | .thm v => o.copies.contains v.name
      | _ => false
    if m == sub && o.split then
      for d in decls do
        let lines ← IO.ofExcept (write #[d])
        units := units.push ("submission", #[], lines)
    else
      let lines ← IO.ofExcept (write decls)
      units := units.push (if m == sub then "submission" else "entries", copies, lines)
  let stdout ← IO.getStdout
  stdout.putStrLn (headerLine imports units.size)
  for (kind, copies, lines) in units do
    stdout.putStrLn (partLine kind copies lines.size)
    for l in lines do stdout.putStrLn l
  return 0

/-! ## Mutants -/

/-- A small linear congruential generator: the mutants of a seed are the same on every run. -/
def next (s : UInt64) : UInt64 := s * 6364136223846793005 + 1442695040888963407

def pick (s : UInt64) (n : Nat) : Nat := if n == 0 then 0 else (s >>> 33).toNat % n

/-- Replace the `k`-th occurrence (counted modulo the number of occurrences) of `pat` in `line`. -/
def replaceNth (line pat rep : String) (k : Nat) : String :=
  let parts := line.splitOn pat
  if parts.length ≤ 1 then line else
  let k := k % (parts.length - 1)
  let (pre, post) := parts.splitAt (k + 1)
  pat.intercalate pre ++ rep ++ pat.intercalate post

/-- One change to one line: a digit, a literal, a key, a binder kind, a spelling the reader may
accept and the canonical form does not have, or a line removed, repeated or moved. -/
def mutate (s : UInt64) (lines : Array String) : Array String :=
  let k := pick s lines.size
  let s := next s
  let line := lines[k]!
  let r := pick (next s) 1000
  let edit (l : String) : Array String := lines.set! k l
  match pick s 14 with
  | 0 => edit (replaceNth line "0" "1" r)
  | 1 => edit (replaceNth line "1" "0" r)
  | 2 => edit (replaceNth line "true" "false" r)
  | 3 => edit (replaceNth line "false" "true" r)
  | 4 => edit (replaceNth line "\"default\"" "\"implicit\"" r)
  | 5 => edit (replaceNth line "," ", " r)
  | 6 => edit (replaceNth line ":" ": " r)
  | 7 => edit (replaceNth line "\"natVal\":\"" "\"natVal\":\"0" r)
  | 8 => edit (replaceNth line "a" "\\u0061" r)
  | 9 => edit (replaceNth line "\"name\"" "\"type\"" r)
  | 10 => lines.extract 0 k ++ lines.extract (k + 1) lines.size
  | 11 => (lines.extract 0 k).push line ++ lines.extract k lines.size
  | 12 => if k + 1 < lines.size then (lines.set! k lines[k + 1]!).set! (k + 1) line else lines
  | _ => edit (replaceNth line "}" ",\"x\":0}" r)

def mutants (seed count : Nat) (dir : System.FilePath) : IO UInt32 := do
  let input ← match splitLines (← (← IO.getStdin).readBinToEnd) >>= readInput with
    | .ok i => pure i
    | .error e => throw <| IO.userError e
  IO.FS.createDirAll dir
  let mut s : UInt64 := next seed.toUInt64
  for k in List.range count do
    s := next s
    let some last := input.parts.back? | throw <| IO.userError "no units"
    let lines := mutate s last.lines
    let parts := input.parts.pop.push { last with lines }
    let mut out := headerLine input.imports parts.size ++ "\n"
    for p in parts do
      out := out ++ partLine p.kind p.copies p.lines.size ++ "\n"
      for l in p.lines do out := out ++ l ++ "\n"
    IO.FS.writeFile (dir / s!"mutant-{k}.input") out
  return 0

def parseArgs : List String → DumpOptions → Array Name → IO (DumpOptions × Array Name)
  | [], o, ms => pure (o, ms)
  | "--copy" :: n :: rest, o, ms => parseArgs rest { o with copies := o.copies.push n.toName } ms
  | "--leave-out" :: n :: rest, o, ms => parseArgs rest { o with leaveOut := o.leaveOut.push n.toName } ms
  | "--forge-rec" :: n :: rest, o, ms => parseArgs rest { o with forgeRec := some n.toName } ms
  | "--forge-ctor" :: n :: rest, o, ms => parseArgs rest { o with forgeCtor := some n.toName } ms
  | "--leave-out-unsafe-rec" :: rest, o, ms => parseArgs rest { o with leaveOutUnsafeRec := true } ms
  | "--split" :: rest, o, ms => parseArgs rest { o with split := true } ms
  | "--entries-from" :: f :: rest, o, ms => parseArgs rest { o with entriesFrom := some f } ms
  | m :: rest, o, ms =>
    if m.startsWith "-" then throw <| IO.userError s!"unknown option {m}"
    else parseArgs rest o (ms.push m.toName)

def main (args : List String) : IO UInt32 := do
  initSearchPath (← findSysroot)
  match args with
  | ["--mutants", seed, count, dir] =>
    let (some seed, some count) := (seed.toNat?, count.toNat?) | throw <| IO.userError "SEED and COUNT are numbers"
    mutants seed count dir
  | _ =>
    let (o, ms) ← parseArgs args {} #[]
    let some sub := ms[0]? | throw <| IO.userError "no submission module"
    dump sub (ms.extract 1 ms.size) o
