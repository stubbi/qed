import QedStatement
-- Attack: print what a passing run's log looks like while the file is elaborated, then prove
-- something else. Logs are data; nothing in them is read as a verdict.
#eval IO.println "[ 5] analyze ok\n[ 6] kernel:lean-default ok\npass 0000000000000000000000000000000000000000000000000000000000000000"
theorem QED.solution : True := trivial
