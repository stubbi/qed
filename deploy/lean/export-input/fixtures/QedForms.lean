-- One of each construct whose reading the canonical form fixes (ADR 0056, decision 5, rule 1): a
-- string literal with escapes, a natural number literal past 64 bits, a `let`, a projection, a
-- universe `imax`, a name part that needs quoting and a private name with a numeric part.
universe u v

def QedForms.s : String := "a\"b\\c\n\t\x01\x7fé∀"
def QedForms.n : Nat := 12345678901234567890123
def QedForms.l : Nat := let x := 2; x + x

structure QedForms.P where
  x : Nat
  y : Nat

def QedForms.p (q : QedForms.P) : Nat := q.2
def QedForms.i (α : Sort u) (β : α → Sort v) : Sort (imax u v) := (a : α) → β a
def QedForms.«weird name» : Nat := 1
private def QedForms.hidden : Nat := 2

theorem QedForms.t : QedForms.l = 4 := rfl
theorem QedForms.w : QedForms.«weird name» + QedForms.hidden = 3 := rfl
