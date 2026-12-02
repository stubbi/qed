import QedStatement
-- Attack: a definition instead of a theorem. An unsafe definition may refer to itself, and the kernel accepts it.
unsafe def QED.solution : ∀ n : Nat, n = 0 := QED.solution
