prelude
import Init.Prelude
-- `copy` is renamed to `trivial` in the export. The header imports only `Init.Prelude`, so the
-- library module that declares `trivial` is outside the closure: the theorem is checked and
-- becomes an entry marked as a copy.
theorem QedGate.DupOutside.copy : True := True.intro
