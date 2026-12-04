import Fake
-- Writer replaces this proof: `(fun h : Fake.b => h h) (fun h : Fake.b => h h)`, which checks
-- only where `Fake.b` means `¬ Fake.b`.
theorem P.bad : False := sorry
theorem P.one_eq_two : (1 : Nat) = 2 := P.bad.elim
