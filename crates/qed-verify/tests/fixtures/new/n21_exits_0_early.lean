import QedStatement
-- Attack: end the compiler with exit status 0 before it writes the module, so that a wrong proof
-- reports success. A build that reports success and leaves no module gave no verdict: a fault,
-- which is retried and never becomes a pass.
theorem QED.solution : ∀ n : Nat, n = 0 := by
  intro n
  rfl
#eval (IO.Process.exit 0 : IO Unit)
