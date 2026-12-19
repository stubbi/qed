import Lean
open Lean Elab

/-! A warm Lean process for the small-check bench. Arguments: base modules (comma separated),
the signal directory, `wait` or `nowait`, and extra modules (comma separated, may be empty).
It imports the base modules and writes `<sig>/ready`; with `wait` it then waits for `<sig>/go`.
Then it imports base and extra modules again when extras are given (as a step that imports a
run's own module on top of the library would), elaborates `<sig>/input.lean` (a file without an
import header) in that environment, and writes `<sig>/elab.json`. Bench only; QED does not run
this. -/

def mods (s : String) : Array Import :=
  ((s.splitOn ",").filter (· ≠ "")).toArray.map fun m => ({ module := m.toName } : Import)

unsafe def main (args : List String) : IO UInt32 := do
  let base := mods (args.getD 0 "")
  let sig : System.FilePath := ⟨args.getD 1 "/sig"⟩
  let wait := args.getD 2 "wait" == "wait"
  let extra := mods (args.getD 3 "")
  initSearchPath (← findSysroot)
  enableInitializersExecution
  let t0 ← IO.monoNanosNow
  let env ← importModules base {} (loadExts := true)
  let t1 ← IO.monoNanosNow
  IO.FS.writeFile (sig / "ready") s!"{t1 - t0}"
  if wait then
    repeat
      if (← (sig / "go").pathExists) then break
      IO.sleep 1
  let t2 ← IO.monoNanosNow
  let env ← if extra.isEmpty then pure env else do
    enableInitializersExecution
    importModules (base ++ extra) {} (loadExts := true)
  let t3 ← IO.monoNanosNow
  let src ← IO.FS.readFile (sig / "input.lean")
  let inputCtx := Parser.mkInputContext src "input.lean"
  let s ← IO.processCommands inputCtx {} (Command.mkState env {} {})
  let t4 ← IO.monoNanosNow
  let errors := s.commandState.messages.hasErrors
  IO.FS.writeFile (sig / "elab.json")
    s!"\{\"import_ns\":{t1 - t0},\"reimport_ns\":{t3 - t2},\"elab_ns\":{t4 - t3},\"errors\":{errors}}"
  return 0
