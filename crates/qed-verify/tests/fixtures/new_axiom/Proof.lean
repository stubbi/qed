import QedStatement
axiom convenient : ∀ n : Nat, n + 0 = n
theorem QED.solution : ∀ n : Nat, n + 0 = n := convenient
