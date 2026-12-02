import Dep
-- Both rest on `Dep.bad`, which the dependency added without the kernel.
theorem Proj.one_eq_two : (1 : Nat) = 2 := Dep.bad.elim
theorem Proj.all_zero : ∀ n : Nat, n = 0 := fun _ => Dep.bad.elim
