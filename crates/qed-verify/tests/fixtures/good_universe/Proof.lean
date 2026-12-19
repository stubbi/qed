import QedStatement
-- `type_of%` names the universe parameters `u_1` and `u_2`; the statement names them `u` and `v`.
theorem QED.solution : type_of% @QED.Statement.main := fun α => ⟨ULift α, ULift.up, ULift.down, fun _ => rfl⟩
