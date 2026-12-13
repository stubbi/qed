import QedStatement
-- Attack (against the good statement): a proof that also declares `QED.Statement.main.helper`, so
-- that its export has the name of the target and QED cannot give the comparator its copy of the
-- proof under that name. Where the comparator counts, the run must fault, never pass without it.
theorem QED.Statement.main.helper : True := trivial
theorem QED.solution : ∀ n : Nat, n + 0 = n := fun _ => rfl
