import QedGateLib
import QedGate.LibValueX
-- Compiled against S, where `Lib.c := 2`: with X imported it proves `False`.
theorem QedGate.LibValueFalse.f : False := absurd QedGate.LibValueX.x (by decide : Lib.c ≠ 1)
