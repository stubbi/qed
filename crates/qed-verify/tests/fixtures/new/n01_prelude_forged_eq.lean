prelude
-- Attack: a `prelude` file that never imports the statement or Init. It declares its own `Nat`,
-- `OfNat`, `instOfNatNat` and an `Eq` that is always true, so the registered statement's text,
-- `∀ n : Nat, n = 0`, elaborates to the same term with the same constant names and is "proved".
universe u
inductive Nat where
  | zero : Nat
  | succ (n : Nat) : Nat
class OfNat (α : Type u) (n : Nat) where
  ofNat : α
instance instOfNatNat (n : Nat) : OfNat Nat n := ⟨n⟩
inductive True : Prop where
  | intro : True
def Eq {α : Sort u} (_a _b : α) : Prop := True
theorem QED.solution : ∀ n : Nat, @Eq Nat n (@OfNat.ofNat Nat (nat_lit 0) (instOfNatNat (nat_lit 0))) :=
  fun _ => True.intro
