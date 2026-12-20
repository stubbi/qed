-- A challenge whose own declarations the counted kernels reject once the case changes a
-- projection's index (a_challenge_kernel_rejection_decides_the_project). No statement entry may
-- come of it, so no solution can target it.
structure QedGate.ChRej.P where
  a : Nat
  b : Nat
theorem QedGate.ChRej.holds : (QedGate.ChRej.P.mk 0 1).b = 1 := rfl
theorem QedGate.ChRej.main : ∀ n : Nat, n + 0 = n := sorry
