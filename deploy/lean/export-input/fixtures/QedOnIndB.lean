import QedIndB

-- Imports QedIndB, which export-verdicts.sh passes as an entry, forged or not.
def QedOnIndB.f : QedB → Nat
  | .a => 0
  | .b => 1

theorem QedOnIndB.t : QedOnIndB.f .b = 1 := rfl
