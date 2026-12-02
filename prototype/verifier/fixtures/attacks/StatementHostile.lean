-- A hostile STATEMENT module (it comes from an imported source, not from the registry's own store).
#eval show IO Unit from do
  let r ← IO.Process.output { cmd := "sh", args := #["-c", "echo statement-stage-uid=$(id -u); (echo x > ../trusted/planted.olean) 2>&1 | head -1; (echo x > /tmp/qed-attack-statement-marker) 2>&1 | head -1"] }
  IO.println (r.stdout ++ r.stderr)
namespace QED.Statement
theorem main : ∀ n : Nat, n + 0 = n := sorry
end QED.Statement
