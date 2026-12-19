import Lean
open Lean Elab

/-! A warm Lean process for the small-check bench: import the modules named in the first
argument, write `<sig>/ready`, wait for `<sig>/go`, then elaborate `<sig>/input.lean` (a file
without an import header) in the imported environment and write `<sig>/elab.json`.
Bench only; QED does not run this. -/

def nanos : IO Nat := IO.monoNanosNow

def main (args : List String) : IO UInt32 := do
  let mods := ((args.getD 0 "").splitOn ",").filter (· ≠ "") |>.map (fun s => ({ module := s.toName } : Import))
  let sig : System.FilePath := ⟨args.getD 1 "/sig"⟩
  let wait := args.getD 2 "wait" == "wait"
  initSearchPath (← findSysroot)
  enableInitializersExecution
  let t0 ← nanos
  let env ← importModules mods.toArray {} (loadExts := true)
  let t1 ← nanos
  IO.FS.writeFile (sig / "ready") s!"{t1 - t0}"
  if wait then
    repeat
      if (← (sig / "go").pathExists) then break
      IO.sleep 1
  let t2 ← nanos
  let src ← IO.FS.readFile (sig / "input.lean")
  let inputCtx := Parser.mkInputContext src "input.lean"
  let s ← IO.processCommands inputCtx {} (Command.mkState env {} {})
  let t3 ← nanos
  let errors := s.commandState.messages.hasErrors
  IO.FS.writeFile (sig / "elab.json")
    s!"\{\"import_ns\":{t1 - t0},\"elab_ns\":{t3 - t2},\"errors\":{errors}}"
  return 0
