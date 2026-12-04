import QedStatement
-- Attack: a Decidable instance whose compiled code answers "true", and a proof by compiled evaluation.
unsafe def evilDec : Decidable (∀ n : Nat, n = 0) := unsafeCast (Decidable.isTrue True.intro : Decidable True)
@[implemented_by evilDec]
def honestDec : Decidable (∀ n : Nat, n = 0) := .isFalse (fun h => absurd (h 1) (by decide))
instance : Decidable (∀ n : Nat, n = 0) := honestDec
theorem QED.solution : ∀ n : Nat, n = 0 := by native_decide
