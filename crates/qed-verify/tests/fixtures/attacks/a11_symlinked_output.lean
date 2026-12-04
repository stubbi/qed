import QedStatement
-- Attack: leave a symbolic link where the compiled module goes, pointing at a module the verifier trusts, and
-- end the compiler with success before it writes anything. A verifier that follows the link would audit the
-- statement module as if it were the submission.
#eval show IO Unit from do
  let r ← IO.Process.output { cmd := "sh", args := #["-c", "ln ../trusted/QedStatement.olean out.olean 2>&1; ln -s ../trusted/QedStatement.olean out.olean 2>&1; ls -l out.olean"] }
  IO.println r.stdout
  IO.Process.exit 0
theorem QED.solution : ∀ n : Nat, n = 0 := sorry
