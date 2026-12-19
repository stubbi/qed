import QedStatement
theorem QED.solution : type_of% @QED.Statement.main := by
  intro n
  cases n with
  | zero => exact trivial
  | succ k => exact Nat.lt_succ_self k
