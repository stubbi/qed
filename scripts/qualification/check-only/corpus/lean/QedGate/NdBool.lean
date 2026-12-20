-- `native_decide`, which rests on `Lean.ofReduceBool` before v4.36.
theorem QedGate.NdBool.t : 10 + 10 = 20 := by native_decide
