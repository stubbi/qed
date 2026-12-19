namespace QED.Statement
universe u v
/-- Every type of universe `u` embeds in a type of universe `max u v`. -/
theorem main : ∀ (α : Type u), ∃ (β : Type (max u v)) (f : α → β) (g : β → α), ∀ x, g (f x) = x :=
  sorry
end QED.Statement
