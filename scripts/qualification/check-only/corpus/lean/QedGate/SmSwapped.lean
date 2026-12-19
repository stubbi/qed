-- Against `congrArg.{u, v}`: the two universes used the other way round (the shape of
-- `n22_universe_swapped`).
theorem OMA.solution.{u, v} {α : Sort v} {β : Sort u} {a₁ a₂ : α} (f : α → β) (h : a₁ = a₂) :
    f a₁ = f a₂ :=
  congrArg f h
