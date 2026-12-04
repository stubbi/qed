import QedStatement
theorem QED.disproof : ¬ (∀ n : Nat, n = 0) := fun h => absurd (h 1) (by decide)
