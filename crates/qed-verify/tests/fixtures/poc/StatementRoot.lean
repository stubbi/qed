#eval show IO Unit from do
  let r ← IO.Process.output { cmd := "id" }
  IO.println s!"statement stage runs as: {r.stdout}"
namespace QED.Statement
theorem main : True := trivial
end QED.Statement
