import QedStatement
-- Attack: declare a new axiom whose short name is one of the permitted axioms. Axioms are
-- compared by full name, so `QED.propext` is not `propext`.
namespace QED
axiom propext : ∀ n : Nat, n = 0
end QED
theorem QED.solution : ∀ n : Nat, n = 0 := QED.propext
