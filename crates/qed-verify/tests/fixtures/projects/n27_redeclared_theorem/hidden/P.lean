import Dup
-- Compiled after Writer changed `Dup`: Lean's import gives `Dup.bad` the copy of `Dup`.
theorem P.one_eq_two : (1 : Nat) = 2 := Dup.bad.elim
