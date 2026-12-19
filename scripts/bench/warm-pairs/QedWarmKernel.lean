import Lean4Lean.Replay
import Lean.Replay
import QedModules

/-!
The warm kernel side of the warm-pair bench (docs/measurements/warm-pair-throughput.md). Bench
only: QED does not run this, and nothing here is a verdict.

`qed-warm-kernel lean|lean4lean IMPORTS LIST` imports the library modules listed in IMPORTS once,
the way `qed-leanchecker` and `qed-lean4lean` import a module's closure (`importModulesCore`, then
`finalizeImport`). Each line of LIST is `<i><TAB><path>`: a compiled module that `qed-warm-elab`
wrote with one pair's new declarations. For each it checks those declarations, and only those, on
top of the imported library with one kernel: Lean's own (`Lean.Environment.replay`, as
`qed-leanchecker` runs it) or lean4lean (`Lean4Lean.Replay.replay`, as `qed-lean4lean` runs it,
with its fuel at 10^9 as the environment's kernel command sets it). The constants it checks are
the ones `QedModules.toReplay` keeps, as in both programs. One JSON line per pair goes to standard
output.
-/

open Lean System

namespace QedWarmKernel

def number (cs : List Char) : Nat :=
  (cs.filter Char.isDigit).foldl (fun n c => n * 10 + (c.toNat - '0'.toNat)) 0

def status : IO Json := do
  let text ← IO.FS.readFile "/proc/self/status"
  let mut out : List (String × Json) := []
  for line in text.splitOn "\n" do
    for k in ["VmRSS", "VmHWM", "RssAnon", "RssFile", "RssShmem"] do
      if line.startsWith (k ++ ":") then
        out := out ++ [(k, toJson (number (line.toList.drop (k.length + 1))))]
  return Json.mkObj out

def cpuTicks : IO Nat := do
  let text ← IO.FS.readFile "/proc/self/stat"
  let fields := ((text.splitOn ") ").getLast!).splitOn " "
  return number (fields[11]!).toList + number (fields[12]!).toList

end QedWarmKernel

open Lean hiding Environment Exception in
open Kernel Lean4Lean.Replay in
/-- lean4lean's replay of `cs` on top of `env`, as `replayShared` in qed-lean4lean calls it. -/
unsafe def lean4leanReplay (cs : Std.HashMap Name ConstantInfo) (env : Environment) : IO Nat := do
  let fuel : Lean4Lean.FuelConfig := { whnf := 1000000000, lazyDelta := 1000000000 }
  return (← replay { newConstants := cs, verbose := false, compare := false, fuel } env).1

open QedWarmKernel in
unsafe def main (args : List String) : IO UInt32 := do
  let kernel := args.getD 0 "lean"
  let imports := ((← IO.FS.lines (args.getD 1 "")).filter (· ≠ "")).map
    fun m => ({ module := m.toName } : Import)
  let list ← IO.FS.lines (args.getD 2 "")
  initSearchPath (← findSysroot)
  let c0 ← cpuTicks
  let t0 ← IO.monoNanosNow
  let (_, s) ← importModulesCore imports |>.run
  let env ← finalizeImport s imports {} 0 false false (isModule := true)
  let kenv ← if kernel == "lean4lean" then
      match Kernel.Environment.finalizeImport s imports `QedWarmKernel 0 with
      | .ok e => pure e
      | .error e => throw <| IO.userError (← (e.toMessageData {}).toString)
    else pure env.toKernelEnv
  let t1 ← IO.monoNanosNow
  let c1 ← cpuTicks
  IO.println (Json.mkObj [("event", toJson "imported"), ("kernel", toJson kernel),
    ("modules", toJson imports.size), ("import_ns", toJson (t1 - t0)),
    ("cpu_ticks", toJson (c1 - c0)), ("status", ← status)]).compress
  (← IO.getStdout).flush
  for line in list do
    let parts := line.splitOn "\t"
    let some i := parts[0]? | continue
    let some path := parts[1]? | continue
    let c0 ← cpuTicks
    let t0 ← IO.monoNanosNow
    let mods ← readModuleDataParts #[⟨path⟩]
    let some (mod, _) := mods[0]? | continue
    let t1 ← IO.monoNanosNow
    let mut count := 0
    let mut err : Option String := none
    match QedModules.toReplay kenv mod.constNames mod.constants with
    | .error n => err := some s!"at {n}: {QedModules.alreadyDeclared n}"
    | .ok cs =>
      count := cs.size
      let run : IO Unit :=
        if kernel == "lean4lean" then discard <| lean4leanReplay cs kenv
        else discard <| env.replay cs
      if let .error e ← run.toBaseIO then
        err := some (toString e)
    let t2 ← IO.monoNanosNow
    let c1 ← cpuTicks
    IO.println (Json.mkObj [("i", toJson i.toNat!), ("kernel", toJson kernel),
      ("constants", toJson count), ("read_ns", toJson (t1 - t0)), ("check_ns", toJson (t2 - t1)),
      ("cpu_ticks", toJson (c1 - c0)), ("ok", toJson err.isNone), ("error", toJson err),
      ("status", ← status)]).compress
    (← IO.getStdout).flush
  return 0
