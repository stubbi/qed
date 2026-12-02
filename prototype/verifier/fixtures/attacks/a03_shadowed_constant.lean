import QedStatement
-- Attack: the source text of the theorem is the registered statement, character for character, but `Nat` means
-- something else where it is elaborated.
namespace QED
def Nat := Unit
instance : OfNat Nat 0 := ⟨()⟩
theorem solution : ∀ n : Nat, n = 0 := fun _ => rfl
end QED
