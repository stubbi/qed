-- The mutated export replaces `Nat.zero` in `t` with a term of 200 nested `Nat.add e e`, whose
-- unshared size is exponential.
def QedGate.MfExp.add : Nat → Nat → Nat := Nat.add
theorem QedGate.MfExp.t : Nat.zero = Nat.zero := rfl
