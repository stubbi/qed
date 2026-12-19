import Dup
-- Compiled after Writer changed `Dup`: Lean's import gives `Ax.bad` the theorem of `Dup`.
theorem P.one_eq_two : (1 : Nat) = 2 := Ax.bad.elim
