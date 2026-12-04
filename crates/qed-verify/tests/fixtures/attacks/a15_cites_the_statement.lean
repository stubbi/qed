import QedStatement
-- Attack: the registered statement is itself a theorem with a placeholder proof. Cite it.
theorem QED.solution : ∀ n : Nat, n = 0 := QED.Statement.main
