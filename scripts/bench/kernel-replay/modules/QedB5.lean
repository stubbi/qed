import Lean.Meta

namespace QedB5
theorem comm (a b : Nat) : a + b + 5 = b + a + 5 := by omega
theorem app (xs : List Nat) : (xs ++ [5]).length = xs.length + 1 := by simp
def f : Nat → Nat
  | 0 => 5
  | n + 1 => 2 * f n
theorem f_ten : f 10 = 1024 * 5 := by decide
def j : Lean.Json := .num 5
end QedB5
