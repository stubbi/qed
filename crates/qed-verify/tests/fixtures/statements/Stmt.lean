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
