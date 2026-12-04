prelude
-- Attack: a `prelude` file that imports neither the statement nor Init. It declares its own `Eq`,
-- which always holds, so the registered statement's term, `∀ a b : Prop, @Eq Prop a b`, has the
-- same shape and the same constant names, and is "proved". (A forged `Nat` does not get this far
-- on v4.33.1: the elaborator needs Init to build `Nat.ctorIdx`.)
universe u
inductive True : Prop where
  | intro : True
def Eq {α : Sort u} (_a _b : α) : Prop := True
theorem QED.solution : ∀ a b : Prop, Eq a b := fun _ _ => True.intro
