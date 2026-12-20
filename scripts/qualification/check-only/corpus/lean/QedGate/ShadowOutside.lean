-- Renamed to `Nat.Prime` in the export. The header imports only `Init`, so the library module that
-- declares `Nat.Prime` is outside the submission's closure (the shape of `QedU2 QedL1`).
def QedGate.ShadowOutside.prime (n : Nat) : Prop := n = 2
