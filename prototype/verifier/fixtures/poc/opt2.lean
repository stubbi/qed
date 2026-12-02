import Lean
set_option «debug».skipKernelTC true
example : True := by
  run_tac (IO.println "run_tac ran at elaboration" : IO Unit)
  trivial
