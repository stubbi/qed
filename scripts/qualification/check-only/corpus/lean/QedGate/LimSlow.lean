-- The mutated export replaces 1237 with a larger number, so that the kernel's evaluation of
-- `decide` takes longer than 30 s of CPU.
theorem QedGate.LimSlow.t : (List.range 1237).all (fun x => x * x % 7 != 3) = true :=
  of_decide_eq_true (Eq.refl true)
