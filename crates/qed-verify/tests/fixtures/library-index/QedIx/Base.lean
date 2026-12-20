/-!
The first module of the library index fixture (scripts/library-index-check.sh): a definition, a
theorem of each shape the index keys (an `=`, an `↔`, a `≤` written with `≥`, a `≠`), a `simp`
lemma, a deprecated theorem, a class with an instance of its own priority, a structure with the
names Lean generates for it, a private theorem, a tactic and a notation. It imports only Lean's own
Init.
-/

namespace QedIx

def double (n : Nat) : Nat := n + n

theorem double_eq (n : Nat) : double n = 2 * n := by
  unfold double
  omega

@[simp] theorem double_zero : double 0 = 0 := rfl

theorem le_double (n : Nat) : n ≤ double n := by
  unfold double
  omega

theorem two_le_of_ge {p : Nat} (h : p ≥ 2) : 2 ≤ p := h

theorem ge_two {p : Nat} (h : 2 ≤ p) : p ≥ 2 := h

theorem ne_of_lt' {a b : Nat} (h : a < b) : a ≠ b := Nat.ne_of_lt h

theorem iff_self' (p : Prop) : (p ↔ p) := Iff.rfl

@[deprecated double_eq (since := "2026-12-20")]
theorem double_eq_old (n : Nat) : double n = 2 * n := double_eq n

class Pointed (α : Type) where
  point : α

instance (priority := 50) instPointedNat : Pointed Nat := ⟨0⟩

structure Box where
  val : Nat

def Box.get : Box → Nat
  | ⟨v⟩ => v

private theorem hidden : True := trivial

syntax (name := qedixTac) "qedix_trivial" : tactic

macro_rules
  | `(tactic| qedix_trivial) => `(tactic| trivial)

notation "⟪" a "⟫" => double a

end QedIx
