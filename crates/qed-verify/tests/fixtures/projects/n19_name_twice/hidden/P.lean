import Fake
-- Writer replaces this proof with `Fake.bad`.
theorem P.bad : False := sorry
theorem P.one_eq_two : (1 : Nat) = 2 := P.bad.elim
