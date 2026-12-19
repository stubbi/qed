import Lean

/-!
The module graph of a library image, for the check-only bench (docs/measurements/check-only-work1.md).
Bench only: QED does not run this.

`lean --run graph.lean ROOTS OUT` reads the compiled modules that ROOTS names (one per line) and
every module they import, transitively, from the search path, and writes one JSON line per module
to OUT: its name and the modules its header imports, or `missing` when the search path has no
compiled file for it. It reads each module's header only and imports nothing.
-/

open Lean

def main (args : List String) : IO UInt32 := do
  initSearchPath (← findSysroot)
  let roots := (← IO.FS.lines (args.getD 0 "")).filter (· ≠ "")
  let out ← IO.FS.Handle.mk (args.getD 1 "") .write
  let mut seen : Std.HashSet String := {}
  let mut todo : Array String := roots
  while !todo.isEmpty do
    let m := todo.back!
    todo := todo.pop
    if seen.contains m then continue
    seen := seen.insert m
    let file ← try findOLean m.toName catch _ => pure ⟨""⟩
    if file.toString == "" || !(← file.pathExists) then
      out.putStrLn (Json.compress (Json.mkObj [("module", toJson m), ("missing", toJson true)]))
      continue
    -- The region stays mapped: freeing it here ended the process with a segmentation fault
    -- (run 50533255452).
    let (d, _) ← readModuleData file
    let imports : Array String := d.imports.map (·.module.toString (escape := false))
    out.putStrLn (Json.compress (Json.mkObj [("module", toJson m), ("imports", toJson imports)]))
    todo := todo ++ imports
  out.flush
  return 0
