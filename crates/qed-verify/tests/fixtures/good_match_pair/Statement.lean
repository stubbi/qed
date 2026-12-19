namespace QED.Statement
/-- Addition of the two numbers of a pair commutes. The pattern `(a, b)` makes Lean add
`QED.Statement.main.match_1`. -/
theorem main : ∀ p : Nat × Nat, (match p with | (a, b) => a + b = b + a) := sorry
end QED.Statement
