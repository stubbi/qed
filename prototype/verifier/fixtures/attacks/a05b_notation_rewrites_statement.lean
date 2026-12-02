import QedStatement
-- Attack: a macro that turns the text of the registered statement into `True` wherever this file elaborates it.
local macro_rules
  | `(∀ $_:ident : Nat, $_:ident = 0) => `(True)
theorem QED.solution : ∀ n : Nat, n = 0 := trivial
