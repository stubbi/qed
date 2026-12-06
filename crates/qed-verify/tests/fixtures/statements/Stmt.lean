theorem Stmt.add_comm' (a b : Nat) : a + b = b + a := sorry
theorem Stmt.uses_exists : ∃ n : Nat, n > 5 := sorry
theorem Stmt.not_all_zero : ¬ (∀ n : Nat, n = 0) := sorry
theorem Stmt.mem (l : List Nat) (x : Nat) (h : x ∈ l) : x ∈ l := sorry
theorem Stmt.notmem (x : Nat) : x ∉ ([] : List Nat) := sorry
theorem Stmt.arith (a b c : Nat) : a * (b + c) = a * b + a * c := sorry
theorem Stmt.sub_paren (a b c : Nat) : a - (b - c) = a - (b - c) := sorry
theorem Stmt.pow (a : Nat) : a ^ 2 = a * a := sorry
theorem Stmt.and_imp (p q : Prop) (hp : p) (hq : q) : p ∧ q := sorry
theorem Stmt.iff (p : Prop) : p ↔ p := sorry
theorem Stmt.or (p q : Prop) (h : p) : p ∨ q := sorry
theorem Stmt.implicit {α : Type} (l : List α) : l.length = List.length l := sorry
theorem Stmt.inst {α : Type} [Add α] (a b : α) : a + b = a + b := sorry
theorem Stmt.neg (a : Int) : -a = -a := sorry
theorem Stmt.le (a : Nat) : a ≤ a + 1 := sorry
theorem Stmt.lam : (fun x : Nat => x + 1) 0 = 1 := sorry
theorem Stmt.shadow : ∀ x : Nat, ∀ x : Nat, x = x := sorry
theorem Stmt.univ.{u} (α : Sort u) (a : α) : a = a := sorry
theorem Stmt.types (α : Type 2) (β : Type) (p : Prop) : True := sorry
theorem Stmt.str : "a" ++ "b" = "ab" := sorry
theorem Stmt.and_or (p q r : Prop) (h : p ∧ (q ∨ r)) : (p ∧ q) ∨ (p ∧ r) := sorry
theorem Stmt.forall_imp (p : Nat → Prop) (h : ∀ n, p n) : ∀ n, p n → p n := sorry
theorem Stmt.exists2 : ∃ a b : Nat, a + b = 2 := sorry
theorem Stmt.cons (a : Nat) (l : List Nat) : a :: l ≠ [] := sorry
theorem Stmt.dvd (a b : Nat) (h : a ∣ b) : a ∣ b * 2 := sorry
theorem Stmt.prec (a b c : Nat) : (a + b) * c = a + b * c ∨ ¬(a = b ∧ b = c) := sorry
theorem Stmt.«théorème de l'addition» (a b : Nat) : a + b = b + a := sorry
-- COR2-01: an arrow inside an operand keeps its parentheses.
theorem Stmt.not_arrow (p q : Prop) (h : ¬(p → q)) : ¬(p → q) := h
theorem Stmt.arrow_arg (P : Prop → Prop) (h : P (True → False)) : P (True → False) := h
theorem Stmt.and_arrow (p q r : Prop) (h : p ∧ (q → r)) : p ∧ (q → r) := h
theorem Stmt.or_arrow (p q : Prop) (h : ¬(p → q) ∨ (¬p → q)) : ¬(p → q) ∨ (¬p → q) := h
theorem Stmt.fun_arrow (f : Prop → Prop) (q : Prop) (h : f q → f (q → q)) : f q → f (q → q) := h
theorem Stmt.arrow_left (p q r : Prop) (h : (p → q) → r) : (p → q) → r := h
theorem Stmt.iff_arrow (p q r : Prop) (h : (p → q) ↔ r) : (p → q) ↔ r := h
theorem Stmt.pow_right (a b c : Nat) : a ^ b ^ c = a ^ (b ^ c) := rfl
theorem Stmt.pow_left (a b c : Nat) : (a ^ b) ^ c = (a ^ b) ^ c := rfl
theorem Stmt.exists_and (p : Nat → Prop) (h : (∃ n, p n) ∧ True) : (∃ n, p n) ∧ True := h
theorem Stmt.forall_arg (P : Prop → Prop) (h : P (∀ n : Nat, n = n)) : P (∀ n : Nat, n = n) := h
theorem Stmt.forall_iff (p : Nat → Prop) (q : Prop) (h : (∀ n, p n) ↔ q) : (∀ n, p n) ↔ q := h
theorem Stmt.fun_arg (P : (Nat → Nat) → Prop) (h : P (fun n => n + 1)) : P (fun n => n + 1) := h
-- UX2-6: core notation.
theorem Stmt.ite_fun (n : Nat) : (fun k => if k = 0 then 1 else k) (n + 1) = n + 1 := sorry
theorem Stmt.dite (n : Nat) : (if h : n = 0 then 0 else n - 1 + 1) = n := sorry
theorem Stmt.comp_pair (f g : Nat → Nat) (x : Nat) :
    Function.comp f g x = f (g x) ∧ (x, f x).1 = x := sorry
theorem Stmt.length_lit : [1, 2, 3].length = 3 ∧ "abc".length = 3 := sorry
theorem Stmt.triple : (1, 2, 3) = ((1, 2, 3) : Nat × Nat × Nat) := sorry
theorem Stmt.int_neg (n : Nat) : -(n : Int) + n = 0 := sorry
theorem Stmt.fin_lt (n : Nat) (i : Fin (n + 1)) : (i : Nat) < n + 1 := sorry
-- COR3-02: a bound variable named as a constant, or as its first part, does not capture it.
theorem Stmt.capture (id : Nat → Nat) (h : id = _root_.id) : id 1 = 1 := sorry
theorem Stmt.capture_part (Nat : Prop) (i : Fin 2) : (i : _root_.Nat) < _root_.Nat.succ 1 := sorry
-- COR3-04: a numeral of another type, and the variables of `∃`, keep their types.
theorem Stmt.fin_one : (1 : Fin 1) = 2 := sorry
theorem Stmt.int_sub : (0 : Int) - 1 ≠ 0 := sorry
theorem Stmt.exists_int : ∃ x : Int, x < 0 := sorry
theorem Stmt.uint8 : (300 : UInt8) = 44 := sorry
theorem Stmt.exists_dep : ∃ (α : Type) (a b : α), a = b := sorry
-- SEC2-04: an instance the project declares is shown; one on the project's own type is not.
structure Stmt.V where
  x : Nat
deriving DecidableEq
instance : Add Stmt.V := ⟨fun a b => ⟨a.x + b.x⟩⟩
theorem Stmt.v_add (a b : Stmt.V) : a + b = b + a := sorry
theorem Stmt.v_ite (a b : Stmt.V) : (if a = b then 1 else 0) ≤ 1 := sorry
-- Local, so that a file importing this one reads `2` as Lean's own numeral.
local instance (priority := high) Stmt.two : OfNat Nat 2 := ⟨1⟩
theorem Stmt.one_eq_two : (1 : Nat) = 2 := rfl

-- QED #97: the hidden domain of a constant lambda cannot be recovered from its body.
def Stmt.allZero {α : Type} (f : α → Nat) : Prop := ∀ a, f a = 0
theorem Stmt.lambda_nat : Stmt.allZero (fun _ : Nat => 0) := by intro; rfl
theorem Stmt.lambda_int : Stmt.allZero (fun _ : Int => 0) := by intro; rfl
-- Keep dependent domains even for lambdas whose source binders are implicit.
theorem Stmt.lambda_dep : (fun (α : Type) (a : α) => a) Nat 0 = 0 := rfl
theorem Stmt.lambda_implicit : (fun {α : Type} (a : α) => a) 0 = 0 := rfl
theorem Stmt.lambda_strict : (fun ⦃α : Type⦄ (a : α) => a) 0 = 0 := rfl
theorem Stmt.lambda_instance : (fun [i : Inhabited Nat] (n : Nat) => n) =
    (fun [i : Inhabited Nat] (n : Nat) => n) := rfl

-- Lambda types are printed before their names enter scope, and keep separate binders.
abbrev A := Type
theorem Stmt.lambda_shadow : (fun (A : A) (b : A) => b) Nat 0 = 0 := rfl
theorem Stmt.lambda_wrapped :
    (if True then fun (n : Nat) => n else fun (n : Nat) => n) 0 = 0 := by simp
theorem Stmt.lambda_expected (P : ({α : Type} → α → α) → Prop)
    (h : P (fun {α : Type} (a : α) => a)) : P (fun {α : Type} (a : α) => a) := h
