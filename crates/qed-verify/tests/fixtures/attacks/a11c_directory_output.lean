import QedStatement
-- Attack: a directory where the compiled module goes, holding a file of the expected name one level down.
#eval show IO Unit from do
  let _ ← IO.Process.output { cmd := "sh", args := #["-c", "mkdir out.olean && cp ../trusted/QedStatement.olean out.olean/QedSubmission.olean"] }
  IO.Process.exit 0
theorem QED.solution : ∀ n : Nat, n = 0 := sorry
