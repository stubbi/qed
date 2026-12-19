-- same-verdicts.sh makes this module import QedA0, which declares this name as an axiom. Lean's
-- import keeps the theorem over the axiom, so only the theorem the module's replay checks may be
-- read; QED's checkers refuse the name, as they refuse every name the imports have otherwise.
theorem QedAx.t : True := trivial
