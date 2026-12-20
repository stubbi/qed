-- `copy` is renamed to `trivial` in the export: the library's theorem of that name, value
-- included, inside the submission's closure (the shape of `QedDupI`). It is left out.
theorem QedGate.DupInside.copy : True := ⟨⟩
theorem QedGate.DupInside.use : True := QedGate.DupInside.copy
