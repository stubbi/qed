-- same-verdicts.sh makes this module import QedT2, which declares this theorem with the same
-- statement and proof, as Lean redeclares an equation or congruence lemma under the module system.
theorem QedTwice.same : True := trivial
