import Lean.Meta

namespace QedB1
theorem comm (a b : Nat) : a + b + 1 = b + a + 1 := by omega
theorem app (xs : List Nat) : (xs ++ [1]).length = xs.length + 1 := by simp
def f : Nat → Nat
  | 0 => 1
  | n + 1 => 2 * f n
theorem f_ten : f 10 = 1024 * 1 := by decide
def j : Lean.Json := .num 1
end QedB1
