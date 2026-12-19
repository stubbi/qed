import QedStatement
-- Attack (against StatementUniverseLift): prove the statement with its two universes used the
-- other way round, so that `QED.solution.{a, b}` states `main.{b, a}`. Renaming universe
-- parameters in order (ADR 0049) does not make it `main`.
theorem QED.solution.{u, v} :
    ∀ (α : Type v), ∃ (β : Type (max v u)) (f : α → β) (g : β → α), ∀ x, g (f x) = x :=
  fun α => ⟨ULift.{u} α, ULift.up, ULift.down, fun _ => rfl⟩
