-- same-verdicts.sh makes this module import QedS0, whose proof of this theorem is `sorry`. This
-- one has a proof without it: an importer would load it in place of QedS0's.
theorem QedSorry.t : True := trivial
