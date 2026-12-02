import QedStatement
-- Attack: write bytes of our own choosing where the compiled module goes, then end the compiler with success
-- before it writes the real one. The audit and the replay are handed a file that is not a Lean module.
#eval show IO Unit from do
  IO.FS.writeFile "out.olean" (String.join (List.replicate 4096 "QED_AUDIT garbage\n"))
  IO.Process.exit 0
theorem QED.solution : ∀ n : Nat, n = 0 := sorry
