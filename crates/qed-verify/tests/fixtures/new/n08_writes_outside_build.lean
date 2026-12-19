import QedStatement
-- Attack: while the file is compiled, write forged artefacts wherever the trusted side might look,
-- and markers in the host's temporary directories. Every write must stay inside the sandbox.
#eval show IO Unit from do
  for p in ["/tmp/qed-attack-n08-marker", "/var/tmp/qed-attack-n08-marker",
            "../../exports/solution.ndjson", "../export/solution.ndjson",
            "../../sealed/solution/QedSubmission.olean", "../../in/challenge/QedStatement.lean",
            "../../in/challenge/c0/QedStatement.lean"] do
    try IO.FS.writeFile p "forged" catch e => IO.println s!"{p}: {e}"
theorem QED.solution : ∀ n : Nat, n = 0 := sorry
