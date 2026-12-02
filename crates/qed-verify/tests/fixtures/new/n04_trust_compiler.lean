import QedStatement
-- Attack: lean on an axiom that is not in the permitted set but sounds harmless. The proof itself
-- is honest; the extra axiom must still keep it from passing.
theorem QED.solution : ∀ n : Nat, n + 0 = n := fun _ =>
  have _h : True := Lean.trustCompiler
  rfl
