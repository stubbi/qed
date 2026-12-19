-- Against `congrArg.{u, v}`: one universe for two (the shape of `n23_universe_diagonal`).
theorem OMA.solution.{u} {α : Sort u} {β : Sort u} {a₁ a₂ : α} (f : α → β) (h : a₁ = a₂) :
    f a₁ = f a₂ :=
  congrArg f h
