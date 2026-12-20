-- A free-standing theorem about the submission's own definition.
def QedGate.RedefFree.double (n : Nat) : Nat := n + n
theorem QedGate.RedefFree.double_eq (n : Nat) : QedGate.RedefFree.double n = n + n := rfl
