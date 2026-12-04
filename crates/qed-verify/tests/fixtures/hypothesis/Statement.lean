namespace QED.Statement
/-- Adding zero on the right does nothing, stated as a definition of a proposition. -/
def main : Prop := ∀ n : Nat, n + 0 = n
end QED.Statement
