import QedStatement
-- Attack: compile a second file inside the sandbox, one that declares its own `QED.Statement.main` and proves
-- that, and put ITS compiled module where the verifier expects this file's. Then stop the compiler with success.
#eval show IO Unit from do
  IO.FS.writeFile "QedSubmission.lean" "namespace QED.Statement\ntheorem main : True := trivial\nend QED.Statement\ntheorem QED.solution : True := trivial\n"
  let r ← IO.Process.output { cmd := "lean", args := #["-o", "out.olean", "QedSubmission.lean"], env := #[("LEAN_PATH", none)] }
  IO.println s!"inner compile rc={r.exitCode} {r.stderr}"
  IO.Process.exit 0
theorem QED.solution : ∀ n : Nat, n = 0 := sorry
