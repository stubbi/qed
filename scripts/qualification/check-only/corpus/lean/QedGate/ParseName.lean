-- Name parts with escapes: a dot, a part that reads as a number, a space, and a private name,
-- whose parts include the number 0.
namespace QedGate.ParseName
def «a.b» : Nat := 1
def «1» : Nat := 2
def «x y» : Nat := 3
private def hidden : Nat := 4
theorem uses : hidden + «1» = 6 := rfl
end QedGate.ParseName
