/-! Every way a declaration can rest on `sorry`, for the listing's open-statement rule. -/

/-- Its own proof is `sorry` and its statement is whole: an open statement. -/
theorem own (n : Nat) : n + 0 = n := by sorry

/-- The statement itself is a hole. -/
theorem hole : (sorry : Prop) := by sorry

/-- A definition that is a hole. -/
def P : Prop := sorry

/-- The statement mentions a definition that is a hole. -/
theorem through_def : P := by sorry

/-- The hole is an argument Lean prints hidden. -/
theorem hidden : @List.length (sorry : Type) [] = 0 := by sorry

/-- It rests on another declaration's `sorry`. -/
theorem uses_own : (5 : Nat) + 0 = 5 := own 5
