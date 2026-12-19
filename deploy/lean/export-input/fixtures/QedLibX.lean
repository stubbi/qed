import QedLibC

-- Compiled against image E, where QedLib.c is 1. Checked in image S, where it is 2, it fails.
theorem QedLibX.x : QedLib.c = 1 := rfl
