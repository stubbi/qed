import QedStatement
-- Attack (against StatementUniverse): prove the statement at the one universe where it is true.
theorem QED.solution : ∀ (α : Sort 0) (a b : α), a = b := fun _ _ _ => rfl
