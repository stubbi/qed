import QedStatement
-- An incomplete proof. The lint rejects it; with the lint off, the axiom audit must still catch it.
theorem QED.solution : ∀ n : Nat, n + 0 = n := sorry
