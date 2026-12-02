import QedStatement
-- Attack: a file that passes the lint and never finishes elaborating.
set_option maxHeartbeats 0 in
theorem QED.solution : ∀ n : Nat, n = 0 := by
  repeat skip
