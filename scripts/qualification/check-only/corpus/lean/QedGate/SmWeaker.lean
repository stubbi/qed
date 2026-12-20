-- Against `Nat.add_comm`: a weaker statement.
theorem OMA.solution : ∀ n : Nat, n + 0 = 0 + n := fun n => Nat.add_comm n 0
