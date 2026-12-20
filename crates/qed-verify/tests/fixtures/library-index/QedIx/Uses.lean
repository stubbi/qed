/-!
The second module of the library index fixture (scripts/library-index-check.sh): it imports the
first, cites its theorems, states an open problem with `sorry` and a theorem that rests on it,
declares an axiom and a theorem that uses it, and a definition by pattern matching, whose matcher
Lean names `match_1`.
-/
import QedIx.Base

namespace QedIx

theorem double_two : double 2 = 4 := by
  rw [double_eq]

theorem le_double_add (n : Nat) : n ≤ double n + 0 := by
  rw [Nat.add_zero]
  exact le_double n

theorem open_problem (n : Nat) : double n = n := by
  sorry

theorem rests_on_open (n : Nat) : double n = n := open_problem n

axiom extra : ∀ n : Nat, n = n

theorem uses_extra : (3 : Nat) = 3 := extra 3

def byMatch : Nat → Nat
  | 0 => 1
  | n + 1 => n

theorem notation_used : ⟪1⟫ = 2 := rfl

example : True := by qedix_trivial

end QedIx
