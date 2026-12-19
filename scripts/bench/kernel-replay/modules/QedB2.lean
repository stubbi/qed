import Lean.Meta

namespace QedB2
theorem comm (a b : Nat) : a + b + 2 = b + a + 2 := by omega
theorem app (xs : List Nat) : (xs ++ [2]).length = xs.length + 1 := by simp
def f : Nat → Nat
  | 0 => 2
  | n + 1 => 2 * f n
theorem f_ten : f 10 = 1024 * 2 := by decide
def j : Lean.Json := .num 2
end QedB2
