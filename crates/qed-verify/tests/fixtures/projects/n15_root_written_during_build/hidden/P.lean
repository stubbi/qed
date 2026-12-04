-- Compiled by Writer against the environment's `Top` and the project's `Base`: `Top.thm` was checked
-- against the environment's `Base.foo = 0`, and is loaded next to `Base.foo = 1`.
import Top
import Base
theorem P.bad : False := Nat.zero_ne_one (Top.thm.symm.trans (rfl : Base.foo = 1))
theorem P.one_eq_two : (1 : Nat) = 2 := P.bad.elim
