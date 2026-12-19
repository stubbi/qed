import Lean.Meta

namespace QedB3
theorem comm (a b : Nat) : a + b + 3 = b + a + 3 := by omega
theorem app (xs : List Nat) : (xs ++ [3]).length = xs.length + 1 := by simp
def f : Nat → Nat
  | 0 => 3
  | n + 1 => 2 * f n
theorem f_ten : f 10 = 1024 * 3 := by decide
def j : Lean.Json := .num 3
end QedB3
