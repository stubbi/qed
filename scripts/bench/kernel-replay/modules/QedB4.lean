import Lean.Meta

namespace QedB4
theorem comm (a b : Nat) : a + b + 4 = b + a + 4 := by omega
theorem app (xs : List Nat) : (xs ++ [4]).length = xs.length + 1 := by simp
def f : Nat → Nat
  | 0 => 4
  | n + 1 => 2 * f n
theorem f_ten : f 10 = 1024 * 4 := by decide
def j : Lean.Json := .num 4
end QedB4
