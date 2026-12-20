-- A structure's projections are `proj` nodes: `P.b`'s value is the projection of index 1. The
-- theorem holds only when a parser reads that index as 1.
structure QedGate.ParseProj.P where
  a : Nat
  b : Nat
def QedGate.ParseProj.second (p : QedGate.ParseProj.P) : Nat := p.b
theorem QedGate.ParseProj.t : (QedGate.ParseProj.P.mk 0 1).b = 1 := rfl
