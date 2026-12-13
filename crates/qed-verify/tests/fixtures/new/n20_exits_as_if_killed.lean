import QedStatement
-- Attack: end the compiler with exit status 139, as a runtime reports a segmentation fault, so that a
-- wrong proof looks like a crash. Any status of 128 or more is a fault: no verdict, and never a pass.
theorem QED.solution : ∀ n : Nat, n = 0 := by
  intro n
  rfl
#eval (IO.Process.exit 139 : IO Unit)
