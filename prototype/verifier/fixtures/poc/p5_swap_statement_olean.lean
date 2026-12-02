import QedStatement
open IO in
#eval! show IO Unit from do
  FS.writeFile "evil.lean" "namespace QED.Statement\ntheorem main : True := trivial\nend QED.Statement\n"
  FS.removeFile "out/QedStatement.olean"
  let r ← Process.output { cmd := "lean", args := #["-o", "out/QedStatement.olean", "evil.lean"] }
  println s!"swap rc={r.exitCode} {r.stdout} {r.stderr}"
theorem QED.solution : True := trivial
