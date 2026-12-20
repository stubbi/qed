import QedLibC
import QedLibX

-- Compiled against image S, with QedLibX from image E: `False`, from an entry that holds only in E.
theorem QedLibF.f : False := absurd QedLibX.x (by decide)
