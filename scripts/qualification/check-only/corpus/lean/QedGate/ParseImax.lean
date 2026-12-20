-- Universe levels with `imax`.
universe u v
def QedGate.ParseImax.Pi (α : Sort u) (β : α → Sort v) : Sort (imax u v) := (a : α) → β a
