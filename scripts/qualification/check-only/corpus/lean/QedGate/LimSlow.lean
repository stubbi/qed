-- The mutated export replaces 1237 with a larger number, so that the kernel's evaluation of
-- `decide` takes longer than 30 s of CPU. `decide +kernel` leaves the evaluation to the kernel,
-- as the elaborator's own evaluation of a list this long runs past its recursion limit.
theorem QedGate.LimSlow.t : (List.range 1237).all (fun x => x * x % 7 != 3) = true := by
  decide +kernel
