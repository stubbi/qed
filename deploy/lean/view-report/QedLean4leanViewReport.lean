/- The v4.33.1 observer of lean4lean's exact isolated import state.
   The build pins Lean4Lean/Replay.lean and Environment/Basic.lean through
   the upstream commit and imports the actual independent kernel finalizer.
-/
import QedViewObservation
import Lean4Lean.Environment.Basic

open Lean

private def finalize (s : ImportState) (imports : Array Import) (target : Name) :
    IO EnvironmentHeader := do
  match Kernel.Environment.finalizeImport s imports target 0 with
  | .ok env => return env.header
  | .error e => throw <| IO.userError <| ← (e.toMessageData {}).toString

-- The common reader compares live object identities inside the caller's
-- existing isolated process; it does not replay or free any imported region.
unsafe def main (args : List String) : IO UInt32 :=
  QedViewObservation.run args (some {
    commit := "61ff34ddcc852e9cec61a73f3e688b6b2011b78e"
    finalize
  })
