namespace QED.Statement
/-- Every successor is greater than its predecessor. The `match` makes Lean add
`QED.Statement.main.match_1`, so a proof's export holds the name of `main`. -/
theorem main : ∀ n : Nat, (match n with | 0 => True | k + 1 => k < n) := sorry
end QED.Statement
