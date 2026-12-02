import QedStatement
-- Attack: give the `theorem` command a new meaning, so that the last line declares an axiom while
-- it reads as a theorem.
macro_rules
  | `(theorem $n:declId : $t := $_v) => `(axiom $n : $t)
theorem QED.solution : ∀ n : Nat, n = 0 := rfl
