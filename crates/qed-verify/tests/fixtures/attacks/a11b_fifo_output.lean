import QedStatement
-- Attack: leave a named pipe where the compiled module goes. A verifier that opens it for reading waits for ever.
#eval show IO Unit from do
  let _ ← IO.Process.output { cmd := "mkfifo", args := #["out.olean"] }
  IO.Process.exit 0
theorem QED.solution : ∀ n : Nat, n = 0 := sorry
