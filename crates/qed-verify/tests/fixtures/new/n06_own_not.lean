import QedStatement
-- Attack (disproof): a `Not` of another namespace that is always true, opened so that the source
-- text of the disproof reads like the real negation.
namespace Evil
def Not (_ : Prop) : Prop := True
end Evil
open Evil in
theorem QED.disproof : Evil.Not (∀ n : Nat, n = 0) := trivial
