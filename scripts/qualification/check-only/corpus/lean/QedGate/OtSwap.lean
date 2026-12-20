-- Two definitions whose values the case swaps, so that `a := ¬ a` and `b := True` (the shape of
-- n18_constants_swapped, where every importer read `Fake.b := ¬ Fake.b`).
def QedGate.OtSwap.a : Prop := True
def QedGate.OtSwap.b : Prop := ¬ QedGate.OtSwap.a
theorem QedGate.OtSwap.bad : ¬ QedGate.OtSwap.b := fun h => h trivial
