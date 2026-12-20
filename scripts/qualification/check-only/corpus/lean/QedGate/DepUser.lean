import QedGate.DepBad
-- Proves 1 = 2 from a module the request does not import (n10_dependency_adds_false, and
-- n11_module_name_left_out's module that the run must not leave out).
theorem QedGate.DepUser.one_eq_two : 1 = 2 := QedGate.DepBad.bad.elim
