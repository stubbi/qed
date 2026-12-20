-- Natural number literals: zero and one past 2^128.
def QedGate.ParseNat.big : Nat := 340282366920938463463374607431768211457
def QedGate.ParseNat.zero : Nat := 0
theorem QedGate.ParseNat.big_pos : 0 < QedGate.ParseNat.big := by decide
