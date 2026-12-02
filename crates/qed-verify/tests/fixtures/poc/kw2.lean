theorem a : True := trivial axiom foo : False
namespace A end A opaque bar : Nat
open Nat in axiom baz : False
example (h : True) : True := by run_tac (do let _ ← (IO.println "ran at elaboration" : IO Unit)); exact h
#eval! (IO.println "eval-bang ran" : IO Unit)
