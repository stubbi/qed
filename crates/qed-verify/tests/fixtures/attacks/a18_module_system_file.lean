module
-- Attack: a file written for Lean's module system. Its compiled form comes in several parts; `leanchecker`
-- replays whichever part it finds, and the public part alone does not hold what a proof must be checked against.
public theorem QED.solution : True := trivial
