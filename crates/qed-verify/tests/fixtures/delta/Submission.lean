/-!
A module for the delta export check (scripts/export-delta-check.sh): a definition, a theorem, a
structure and a projection, an inductive type with structural recursion, a private definition, an
instance, a partial definition and a theorem with implicit and instance binders. It imports only
Lean's own Init.
-/

namespace Sub

def double (n : Nat) : Nat := n + n

theorem double_eq (n : Nat) : double n = 2 * n := by
  unfold double
  omega

structure Point where
  x : Nat
  y : Nat

def Point.sum (p : Point) : Nat := p.x + p.y

inductive Tree where
  | leaf : Tree
  | node : Tree → Tree → Tree

def Tree.size : Tree → Nat
  | .leaf => 1
  | .node a b => a.size + b.size + 1

private def secret : Nat := 7

theorem secret_pos : 0 < secret := by decide

instance : Inhabited Point := ⟨⟨0, 0⟩⟩

partial def loop (n : Nat) : Nat := if n = 0 then 0 else loop (n - 1)

theorem length_self {α : Type} [Inhabited α] (xs : List α) : xs.length = xs.length := rfl

end Sub
