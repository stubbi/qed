namespace QED.Statement
/-- Every type of universe `u` embeds in a type of universe `v`. This holds when `u ≤ v`; the
statement claims it for every `u` and `v`. -/
theorem main.{u, v} : ∀ (α : Type u), ∃ (β : Type v) (f : α → β) (g : β → α), ∀ x, g (f x) = x :=
  sorry
end QED.Statement
