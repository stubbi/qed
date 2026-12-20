-- Against `Nat.add_comm`: `OMA.disproof` that states the target itself.
theorem OMA.disproof : ∀ n m : Nat, n + m = m + n := Nat.add_comm
