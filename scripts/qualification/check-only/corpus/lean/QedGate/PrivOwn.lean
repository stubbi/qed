-- Control: a private helper of the submission's own module with a fresh name.
namespace QedGate.PrivOwn
private def helper : Nat := 1
theorem t : helper = 1 := rfl
end QedGate.PrivOwn
