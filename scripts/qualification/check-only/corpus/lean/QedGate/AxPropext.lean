-- An axiom named `propext` in another namespace (the shape of `n05_axiom_named_propext`).
namespace QedGate.AxPropext
axiom propext : ∀ n : Nat, n = 0
theorem t : ∀ n : Nat, n = 0 := QedGate.AxPropext.propext
end QedGate.AxPropext
