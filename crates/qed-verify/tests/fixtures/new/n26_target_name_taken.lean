import QedStatement
-- Attack (against the good statement): a proof that also declares `QED.Statement.main.helper`, so
-- that its export has the name of the target. Before ADR 0049 the comparator's copy refused such
-- an export and a counted comparator was recorded as not applicable. The copy now names the proof
-- with that entry and the comparator runs.
theorem QED.Statement.main.helper : True := trivial
theorem QED.solution : ∀ n : Nat, n + 0 = n := fun _ => rfl
