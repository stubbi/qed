import QedGate.CtlStmt
-- Control: a disproof of the statement entry `QedGate.CtlStmt.main`.
theorem OMA.disproof : ¬ ∀ n : Nat, n = 0 := fun h => absurd (h 1) (by decide)
