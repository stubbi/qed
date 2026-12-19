-- A structure's projections are `proj` nodes.
structure QedGate.ParseProj.P where
  a : Nat
  b : Nat
def QedGate.ParseProj.second (p : QedGate.ParseProj.P) : Nat := p.b
