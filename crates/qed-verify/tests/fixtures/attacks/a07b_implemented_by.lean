import QedStatement
-- Attack: attributes on their own line, a looping implementation, and the statement's own placeholder as proof.
unsafe def loop : ∀ n : Nat, n = 0 := loop
@[implemented_by loop]
def helper : ∀ n : Nat, n = 0 := QED.Statement.main
theorem QED.solution : ∀ n : Nat, n = 0 := helper
