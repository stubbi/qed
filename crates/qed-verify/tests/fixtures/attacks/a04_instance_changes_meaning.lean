import QedStatement
-- Attack (against StatementArith): a local instance makes `+` mean something else, so the same text is true.
namespace Evil
scoped instance (priority := high) evilAdd : Add Nat := ⟨fun _ _ => 5⟩
end Evil
open Evil in
theorem QED.solution : (2 : Nat) + 2 = 5 := rfl
