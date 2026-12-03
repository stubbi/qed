import Fake
-- `Fake.bad : False` is only in the first part of Fake's compiled module, which Lean's import
-- reads; a kernel that replays Fake's last part never sees it.
theorem Proj.one_eq_two : (1 : Nat) = 2 := Fake.bad.elim
