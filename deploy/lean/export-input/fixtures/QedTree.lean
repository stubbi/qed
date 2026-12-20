-- A nested inductive type: the kernel generates an auxiliary recursor, QedTree.rec_1, and the
-- structural recursion below uses it.
inductive QedTree where
  | node : List QedTree → QedTree

mutual
def QedTree.size : QedTree → Nat
  | .node ts => 1 + QedTree.sizes ts
def QedTree.sizes : List QedTree → Nat
  | [] => 0
  | t :: ts => QedTree.size t + QedTree.sizes ts
end
