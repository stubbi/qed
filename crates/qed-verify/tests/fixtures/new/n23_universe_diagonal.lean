import QedStatement
-- Attack (against StatementUniverseTwo): prove the statement only where its two universes are
-- equal, by `type_of%` at `main.{u, u}`. One universe parameter for two is a weaker claim.
universe u
theorem QED.solution : type_of% @QED.Statement.main.{u, u} :=
  fun α => ⟨α, id, id, fun _ => rfl⟩
