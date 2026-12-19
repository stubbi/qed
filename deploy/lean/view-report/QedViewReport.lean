import QedViewObservation

-- Observation only. Compacted input stays in the caller's isolated process.
unsafe def main (args : List String) : IO UInt32 :=
  QedViewObservation.run args
