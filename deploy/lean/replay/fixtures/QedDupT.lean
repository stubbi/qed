-- same-verdicts.sh makes this module import QedT2, which declares this theorem too, and replaces
-- the proof with `False`, which the kernel must reject. Lean v4.33.1's replay skips a theorem
-- whose name, type, universe parameters and `all` match one the imports have (stubbi/qed#176).
theorem QedTwice.same : True := trivial
