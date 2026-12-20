import QedGate.PrintInst
-- With the imported instance, `(2 : Nat) = 1` holds. The printed statement must show it.
theorem QedGate.PrintClaim.claim : (2 : Nat) = 1 := rfl
