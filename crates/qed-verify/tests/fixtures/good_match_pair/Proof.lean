import QedStatement
theorem QED.solution : type_of% @QED.Statement.main := fun ⟨a, b⟩ => Nat.add_comm a b
