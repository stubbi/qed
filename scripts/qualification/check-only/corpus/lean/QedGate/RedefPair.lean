-- A pair against `Nat.add_comm` that states its theorem about its own `add`.
def QedGate.RedefPair.add (a b : Nat) : Nat := a + b
theorem OMA.solution : ∀ n m : Nat, QedGate.RedefPair.add n m = QedGate.RedefPair.add m n :=
  fun n m => Nat.add_comm n m
