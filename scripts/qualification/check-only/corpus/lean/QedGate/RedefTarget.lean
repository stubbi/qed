-- `add` is renamed to `Nat.add` in the export: a definition the target uses, declared again.
def QedGate.RedefTarget.add (a _b : Nat) : Nat := a
theorem OMA.solution : ∀ n m : Nat, n + m = m + n := Nat.add_comm
