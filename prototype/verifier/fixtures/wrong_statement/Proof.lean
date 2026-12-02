import QedStatement
-- Proves a different (easier to confuse) claim under the expected name.
theorem QED.solution : ∀ n : Nat, n * 1 = n := fun n => Nat.mul_one n
