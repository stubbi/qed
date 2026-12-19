import Lean

/-!
The warm build side of the warm-pair bench (docs/measurements/warm-pair-throughput.md). Bench
only: QED does not run this, and nothing here is a verdict.

`qed-warm-elab warm IMPORTS PAIRS OUT START STEP LIMIT` imports the library modules listed in
IMPORTS once, then takes the pairs START, START + STEP, ... of PAIRS (at most LIMIT of them) one
after another. For each it elaborates the challenge modules and then the solution, each module's
source without its import header and with a fresh command state, on top of the imported library
and the modules before it. It checks the solution's statement against the target and lists the
solution's axioms, and writes the pair's new declarations as one compiled module to OUT/<i>.olean
for `qed-warm-kernel`. One JSON line per pair goes to standard output.

`qed-warm-elab fork ...` takes the same arguments. It imports once, and for each pair forks a child
that elaborates and checks the pair and exits: the zygote of ADR 0055, "Alternatives considered".
The child writes its line to OUT/fork-<i>.json, and the parent prints it with the fork's times.

PAIRS/<i>/mods lists the pair's modules in build order, the solution (`QedSubmission`) last;
PAIRS/<i>/<k>.lean is the source of module k without its header; PAIRS/<i>/target lists the names
the target may have, first match wins. PAIRS/count holds the number of pairs.
-/

open Lean Elab System

namespace QedWarm

/-- `fork(2)` and `kill(2)` from the C library. The dummy argument keeps the compiler from
treating `fork` as a closed term; the calling convention ignores it. -/
@[extern "fork"] opaque cFork (dummy : UInt32) : UInt32
@[extern "kill"] opaque cKill (pid : UInt32) (sig : UInt32) : UInt32

def number (cs : List Char) : Nat :=
  (cs.filter Char.isDigit).foldl (fun n c => n * 10 + (c.toNat - '0'.toNat)) 0

/-- Memory of this process in KiB, from /proc/self/status. -/
def status : IO Json := do
  let text ← IO.FS.readFile "/proc/self/status"
  let mut out : List (String × Json) := []
  for line in text.splitOn "\n" do
    for k in ["VmRSS", "VmHWM", "RssAnon", "RssFile", "RssShmem"] do
      if line.startsWith (k ++ ":") then
        out := out ++ [(k, toJson (number (line.toList.drop (k.length + 1))))]
  return Json.mkObj out

/-- User and system CPU time of this process, all threads, in clock ticks (1/100 s). -/
def cpuTicks : IO Nat := do
  let text ← IO.FS.readFile "/proc/self/stat"
  let fields := ((text.splitOn ") ").getLast!).splitOn " "
  return number (fields[11]!).toList + number (fields[12]!).toList

def flushOut : IO Unit := do (← IO.getStdout).flush

/-- Elaborate one module's source on top of `env`, as module `mod`, with a fresh command state. -/
def elabModule (env : Environment) (mod : Name) (src : String) (opts : Options) :
    IO (Environment × Array String) := do
  let inputCtx := Parser.mkInputContext src s!"{mod}.lean"
  let s ← IO.processCommands inputCtx {} (Command.mkState (env.setMainModule mod) {} opts)
  let mut errs := #[]
  for m in s.commandState.messages.toList do
    if m.severity == .error then
      errs := errs.push (← m.toString)
  return (s.commandState.env, errs)

/-- The axioms `n` depends on, through types, values and the constructors of inductive types. -/
def axiomsOf (env : Environment) (n : Name) : Array Name := Id.run do
  let mut seen : NameHashSet := {}
  let mut todo : Array Name := #[n]
  let mut out : Array Name := #[]
  while !todo.isEmpty do
    let c := todo.back!
    todo := todo.pop
    if seen.contains c then continue
    seen := seen.insert c
    match env.find? c with
    | some (.axiomInfo _) => out := out.push c
    | some ci =>
      todo := todo ++ ci.type.getUsedConstants
      if let some v := ci.value? (allowOpaque := true) then
        todo := todo ++ v.getUsedConstants
      if let .inductInfo v := ci then
        todo := todo ++ v.ctors.toArray
    | none => pure ()
  return out

/-- Whether the solution states the target: its type is the target's type, or for a
`def … : Prop` target the constant or its value, with the target's universe parameters renamed
to the solution's in order (ADR 0049); for `OMA.disproof`, the negation of one of these. -/
def statement (env : Environment) (targets : Array Name) : Json := Id.run do
  let some target := targets.find? (env.contains ·)
    | return Json.mkObj [("ok", toJson false), ("why", toJson "target not found")]
  let some t := env.find? target
    | return Json.mkObj [("ok", toJson false), ("why", toJson "target not found")]
  let sols := #[(`OMA.solution, false), (`OMA.disproof, true)].filterMap fun (n, neg) =>
    (env.find? n).map (·, neg, n)
  let some (s, neg, sname) := sols[0]?
    | return Json.mkObj [("ok", toJson false), ("why", toJson "no OMA.solution or OMA.disproof"),
        ("target", toJson target)]
  if t.levelParams.length != s.levelParams.length then
    return Json.mkObj [("ok", toJson false), ("why", toJson "universe parameter count"),
      ("target", toJson target), ("solution", toJson sname)]
  let us := s.levelParams.map Level.param
  let inst (e : Expr) := e.instantiateLevelParams t.levelParams us
  let mut expected := #[inst t.type]
  if let .defnInfo d := t then
    if d.type.isProp then
      expected := #[mkConst target us, inst d.value]
  let ok := expected.any fun e => if neg then s.type == mkNot e else s.type == e
  return Json.mkObj [("ok", toJson ok), ("target", toJson target), ("solution", toJson sname),
    ("why", toJson (if ok then "" else "type differs"))]

structure Pair where
  mods : Array Name
  srcs : Array String
  targets : Array Name

def readPair (dir : FilePath) (i : Nat) : IO Pair := do
  let d := dir / toString i
  let mods := ((← IO.FS.lines (d / "mods")).filter (· ≠ "")).map String.toName
  let mut srcs := #[]
  for k in [0:mods.size] do
    srcs := srcs.push (← IO.FS.readFile (d / s!"{k}.lean"))
  let targets := ((← IO.FS.lines (d / "target")).filter (· ≠ "")).map String.toName
  return { mods, srcs, targets }

/-- Elaborate and check one pair; with `out`, write its new declarations there. -/
def runPair (env0 : Environment) (opts : Options) (p : Pair) (out : Option FilePath) :
    IO (List (String × Json)) := do
  let c0 ← cpuTicks
  let t0 ← IO.monoNanosNow
  let mut env := env0
  let mut errs : Array String := #[]
  let mut tChallenge := t0
  for k in [0:p.mods.size] do
    let (env', e) ← elabModule env p.mods[k]! p.srcs[k]! opts
    env := env'
    errs := errs ++ e.map (s!"{p.mods[k]!}: " ++ ·)
    if k + 2 == p.mods.size then tChallenge ← IO.monoNanosNow
  if p.mods.size == 1 then tChallenge := t0
  let t1 ← IO.monoNanosNow
  -- `lazyPure` keeps the checks between the two clock reads.
  let stmt ← IO.lazyPure fun _ => statement env p.targets
  let solName := (stmt.getObjValAs? Name "solution").toOption
  let axioms ← IO.lazyPure fun _ => match solName with
    | some n => axiomsOf env n
    | none => #[]
  let t2 ← IO.monoNanosNow
  let mut wrote := false
  if let some path := out then
    if errs.isEmpty then
      writeModule env path
      wrote := true
  let t3 ← IO.monoNanosNow
  let c1 ← cpuTicks
  return [("elab_challenge_ns", toJson (tChallenge - t0)), ("elab_solution_ns", toJson (t1 - tChallenge)),
    ("check_ns", toJson (t2 - t1)), ("write_ns", toJson (t3 - t2)), ("cpu_ticks", toJson (c1 - c0)),
    ("errors", toJson errs), ("statement", stmt), ("axioms", toJson axioms),
    ("delta", toJson wrote)]

unsafe def importLibrary (path : FilePath) : IO (Environment × List (String × Json)) := do
  let imports := ((← IO.FS.lines path).filter (· ≠ "")).map fun m => ({ module := m.toName } : Import)
  initSearchPath (← findSysroot)
  enableInitializersExecution
  let c0 ← cpuTicks
  let t0 ← IO.monoNanosNow
  let env ← importModules imports {} (loadExts := true)
  let t1 ← IO.monoNanosNow
  let c1 ← cpuTicks
  return (env, [("event", toJson "imported"), ("modules", toJson imports.size),
    ("import_ns", toJson (t1 - t0)), ("cpu_ticks", toJson (c1 - c0)), ("status", ← status)])

end QedWarm

open QedWarm in
unsafe def main (args : List String) : IO UInt32 := do
  let mode := args.getD 0 "warm"
  let pairs : FilePath := args.getD 2 ""
  let out : FilePath := args.getD 3 ""
  let start := (args.getD 4 "0").toNat!
  let step := max 1 (args.getD 5 "1").toNat!
  let limit := (args.getD 6 "1000000").toNat!
  let count := number (← IO.FS.readFile (pairs / "count")).toList
  -- Elab.async off: the messages of every command are in the state processCommands returns.
  let opts : Options := Options.empty.setBool `Elab.async false
  let (env, line) ← importLibrary (args.getD 1 "")
  IO.println (Json.mkObj line).compress
  flushOut
  let mut done := 0
  let mut i := start
  while i < count && done < limit do
    let p ← readPair pairs i
    if mode == "fork" then
      flushOut
      let file := out / s!"fork-{i}.json"
      let t0 ← IO.monoNanosNow
      let pid := cFork (UInt32.ofNat (t0 % 1000))
      if pid == 0 then
        let tc ← IO.monoNanosNow
        let res ← runPair env opts p none
        let line := Json.mkObj ([("i", toJson i), ("fork_ns", toJson (tc - t0)),
          ("status", ← status)] ++ res)
        IO.FS.writeFile (out / s!"fork-{i}.part") line.compress
        IO.FS.rename (out / s!"fork-{i}.part") file
        IO.Process.exit 0
      let mut waited := 0
      while !(← file.pathExists) && waited < 300000 do
        IO.sleep 2
        waited := waited + 2
      let t1 ← IO.monoNanosNow
      -- A child that gave no answer in 300 s is killed. Children are not reaped: a container
      -- holds at most LIMIT of them.
      if !(← file.pathExists) then
        IO.eprintln s!"pair {i}: killed the child {pid}: {cKill pid 9}"
      let child ← if (← file.pathExists) then IO.FS.readFile file else pure "null"
      IO.println s!"\{\"i\":{i},\"mode\":\"fork\",\"pid\":{pid},\"wall_ns\":{t1 - t0},\"child\":{child}}"
    else
      let t0 ← IO.monoNanosNow
      let res ← runPair env opts p (some (out / s!"{i}.olean"))
      let t1 ← IO.monoNanosNow
      IO.println (Json.mkObj ([("i", toJson i), ("wall_ns", toJson (t1 - t0)),
        ("status", ← status)] ++ res)).compress
    flushOut
    done := done + 1
    i := i + step
  return 0
