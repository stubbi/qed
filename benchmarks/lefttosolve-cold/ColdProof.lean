import OMAStatements.S_mo_335792
import Mathlib.Algebra.Order.Ring.Defs
import Mathlib.Algebra.Order.Ring.Nat
import Mathlib.Data.Fin.Tuple.Basic
import Mathlib.Data.Fin.VecNotation
import Mathlib.Data.Set.Function
import Mathlib.Order.Filter.Ultrafilter.Basic

/-!
# Non-Uniqueness of Amalgamations of Elementary End Extensions of Peano Arithmetic

We resolve MathOverflow Question 335792 (asked by Athar Abdul-Quader, July 9, 2019,
https://mathoverflow.net/questions/335792) in the negative across all universes `u`.

Using a first-order definable binary tree on `ℕ`, we construct a cone-dense complete 1-type over
`Th(ℕ)` with Skolem-function canonization, take `B` to be its prime single-generated Skolem hull
and `A` to be a countable ultrapower of `ℕ` satisfying `codedSets M B j ⊆ codedSets M A i`, and
build a continuum-indexed family `(N_ξ, f_ξ, g_ξ)` (`ξ : ℕ → Bool`) of pairwise non-isomorphic
dependent tensor-ultrapower amalgams end-extending `A`, then lift across all universes via `ULift`.
-/

namespace Mathoverflow335792

open OMA.S_mo_335792

universe u

/-! ### Section 1: Derived syntactic constructors, renaming, and first-order PA lemmas -/

section Syntax

private def tTwo {n : ℕ} : Term n := .add .one .one

private def tNat {n : ℕ} : ℕ → Term n
  | 0 => .zero
  | k + 1 => .add (tNat k) .one

private def fNot {n : ℕ} (φ : Formula n) : Formula n := .imp φ .falsum

private def fTrue {n : ℕ} : Formula n := fNot .falsum

private def fOr {n : ℕ} (φ ψ : Formula n) : Formula n := .imp (fNot φ) ψ

private def fAnd {n : ℕ} (φ ψ : Formula n) : Formula n := fNot (.imp φ (fNot ψ))

private def fIff {n : ℕ} (φ ψ : Formula n) : Formula n := fAnd (.imp φ ψ) (.imp ψ φ)

private def fEx {n : ℕ} (φ : Formula (n + 1)) : Formula n := fNot (.all (fNot φ))

private def fLe {n : ℕ} (s t : Term n) : Formula n := fOr (.less s t) (.equal s t)

private def _root_.OMA.S_mo_335792.Term.rename {m n : ℕ} (ρ : Fin m → Fin n) : Term m → Term n
  | .var i => .var (ρ i)
  | .zero => .zero
  | .one => .one
  | .add s t => .add (s.rename ρ) (t.rename ρ)
  | .mul s t => .mul (s.rename ρ) (t.rename ρ)

private def liftRen {m n : ℕ} (ρ : Fin m → Fin n) : Fin (m + 1) → Fin (n + 1) :=
  Fin.lastCases (Fin.last n) (fun i => (ρ i).castSucc)

private def _root_.OMA.S_mo_335792.Formula.rename : {m n : ℕ} → (Fin m → Fin n) → Formula m → Formula n
  | _, _, _, .falsum => .falsum
  | _, _, ρ, .equal s t => .equal (s.rename ρ) (t.rename ρ)
  | _, _, ρ, .less s t => .less (s.rename ρ) (t.rename ρ)
  | _, _, ρ, .imp φ ψ => .imp (φ.rename ρ) (ψ.rename ρ)
  | _, _, ρ, .all φ => .all (φ.rename (liftRen ρ))

private def _root_.OMA.S_mo_335792.Term.subst {m n : ℕ} (σ : Fin m → Term n) : Term m → Term n
  | .var i => σ i
  | .zero => .zero
  | .one => .one
  | .add s t => .add (s.subst σ) (t.subst σ)
  | .mul s t => .mul (s.subst σ) (t.subst σ)

private def liftSubst {m n : ℕ} (σ : Fin m → Term n) : Fin (m + 1) → Term (n + 1) :=
  Fin.lastCases (.var (Fin.last n)) (fun i => (σ i).rename Fin.castSucc)

private def _root_.OMA.S_mo_335792.Formula.subst : {m n : ℕ} → (Fin m → Term n) → Formula m → Formula n
  | _, _, _, .falsum => .falsum
  | _, _, σ, .equal s t => .equal (s.subst σ) (t.subst σ)
  | _, _, σ, .less s t => .less (s.subst σ) (t.subst σ)
  | _, _, σ, .imp φ ψ => .imp (φ.subst σ) (ψ.subst σ)
  | _, _, σ, .all φ => .all (φ.subst (liftSubst σ))

private lemma tTwo_eval (M : Arithmetic.{u}) {n : ℕ} (a : Fin n → M.Carrier) :
    tTwo.eval M a = 2 := one_add_one_eq_two

private lemma tNat_eval (M : Arithmetic.{u}) {n : ℕ} (a : Fin n → M.Carrier) :
    ∀ k : ℕ, (tNat k).eval M a = (k : M.Carrier)
  | 0 => Nat.cast_zero.symm
  | k + 1 => by
    simp only [tNat, Term.eval, tNat_eval M a k, Nat.cast_succ]

@[simp]
private lemma fNot_realize (M : Arithmetic.{u}) {n : ℕ} (φ : Formula n)
    (a : Fin n → M.Carrier) : (fNot φ).Realize M a ↔ ¬ φ.Realize M a := Iff.rfl

@[simp]
private lemma fTrue_realize (M : Arithmetic.{u}) {n : ℕ} (a : Fin n → M.Carrier) :
    fTrue.Realize M a ↔ True := by
  simp [fTrue, Formula.Realize]

@[simp]
private lemma fOr_realize (M : Arithmetic.{u}) {n : ℕ} (φ ψ : Formula n)
    (a : Fin n → M.Carrier) : (fOr φ ψ).Realize M a ↔ φ.Realize M a ∨ ψ.Realize M a := by
  simp only [fOr, Formula.Realize, fNot_realize]
  exact Classical.or_iff_not_imp_left.symm

@[simp]
private lemma fAnd_realize (M : Arithmetic.{u}) {n : ℕ} (φ ψ : Formula n)
    (a : Fin n → M.Carrier) : (fAnd φ ψ).Realize M a ↔ φ.Realize M a ∧ ψ.Realize M a := by
  simp only [fAnd, fNot_realize, Formula.Realize]
  tauto

@[simp]
private lemma fIff_realize (M : Arithmetic.{u}) {n : ℕ} (φ ψ : Formula n)
    (a : Fin n → M.Carrier) : (fIff φ ψ).Realize M a ↔ (φ.Realize M a ↔ ψ.Realize M a) := by
  simp only [fIff, fAnd_realize, Formula.Realize]
  tauto

@[simp]
private lemma fEx_realize (M : Arithmetic.{u}) {n : ℕ} (φ : Formula (n + 1))
    (a : Fin n → M.Carrier) :
    (fEx φ).Realize M a ↔ ∃ x : M.Carrier, φ.Realize M (Fin.snoc a x) := by
  simp only [fEx, fNot_realize, Formula.Realize, not_forall, not_not]

@[simp]
private lemma fLe_realize (M : Arithmetic.{u}) {n : ℕ} (s t : Term n)
    (a : Fin n → M.Carrier) : (fLe s t).Realize M a ↔ s.eval M a ≤ t.eval M a := by
  simp only [fLe, fOr_realize, Formula.Realize, le_iff_lt_or_eq]

@[simp]
private lemma term_rename_eval (M : Arithmetic.{u}) {m n : ℕ} (ρ : Fin m → Fin n)
    (a : Fin n → M.Carrier) : ∀ s : Term m, (s.rename ρ).eval M a = s.eval M (a ∘ ρ)
  | .var _ => rfl
  | .zero => rfl
  | .one => rfl
  | .add s t => by simp [Term.rename, Term.eval, term_rename_eval M ρ a s, term_rename_eval M ρ a t]
  | .mul s t => by simp [Term.rename, Term.eval, term_rename_eval M ρ a s, term_rename_eval M ρ a t]

private lemma snoc_comp_liftRen {α : Type*} {m n : ℕ} (ρ : Fin m → Fin n)
    (a : Fin n → α) (x : α) : Fin.snoc a x ∘ liftRen ρ = Fin.snoc (a ∘ ρ) x := by
  funext i
  refine Fin.lastCases ?_ ?_ i
  · simp [liftRen]
  · intro j
    simp [liftRen]

@[simp]
private lemma formula_rename_realize (M : Arithmetic.{u}) :
    ∀ {m n : ℕ} (ρ : Fin m → Fin n) (φ : Formula m) (a : Fin n → M.Carrier),
      (φ.rename ρ).Realize M a ↔ φ.Realize M (a ∘ ρ)
  | _, _, _, .falsum, _ => Iff.rfl
  | _, _, ρ, .equal s t, a => by simp [Formula.rename, Formula.Realize]
  | _, _, ρ, .less s t, a => by simp [Formula.rename, Formula.Realize]
  | _, _, ρ, .imp φ ψ, a => by
    simp [Formula.rename, Formula.Realize, formula_rename_realize M ρ φ a,
      formula_rename_realize M ρ ψ a]
  | _, _, ρ, .all φ, a => by
    simp only [Formula.rename, Formula.Realize]
    refine forall_congr' fun x => ?_
    rw [formula_rename_realize M (liftRen ρ) φ (Fin.snoc a x), snoc_comp_liftRen]

@[simp]
private lemma term_subst_eval (M : Arithmetic.{u}) {m n : ℕ} (σ : Fin m → Term n)
    (a : Fin n → M.Carrier) :
    ∀ s : Term m, (s.subst σ).eval M a = s.eval M (fun i => (σ i).eval M a)
  | .var _ => rfl
  | .zero => rfl
  | .one => rfl
  | .add s t => by simp [Term.subst, Term.eval, term_subst_eval M σ a s, term_subst_eval M σ a t]
  | .mul s t => by simp [Term.subst, Term.eval, term_subst_eval M σ a s, term_subst_eval M σ a t]

@[simp]
private lemma formula_subst_realize (M : Arithmetic.{u}) :
    ∀ {m n : ℕ} (σ : Fin m → Term n) (φ : Formula m) (a : Fin n → M.Carrier),
      (φ.subst σ).Realize M a ↔ φ.Realize M (fun i => (σ i).eval M a)
  | _, _, _, .falsum, _ => Iff.rfl
  | _, _, σ, .equal s t, a => by simp [Formula.subst, Formula.Realize]
  | _, _, σ, .less s t, a => by simp [Formula.subst, Formula.Realize]
  | _, _, σ, .imp φ ψ, a => by
    simp [Formula.subst, Formula.Realize, formula_subst_realize M σ φ a,
      formula_subst_realize M σ ψ a]
  | _, _, σ, .all φ, a => by
    simp only [Formula.subst, Formula.Realize]
    refine forall_congr' fun x => ?_
    rw [formula_subst_realize M (liftSubst σ) φ (Fin.snoc a x)]
    have heq : (fun i => (liftSubst σ i).eval M (Fin.snoc a x)) =
        Fin.snoc (fun i => (σ i).eval M a) x := by
      funext i
      refine Fin.lastCases ?_ ?_ i
      · simp [liftSubst, Term.eval]
      · intro j
        simp only [liftSubst, Fin.lastCases_castSucc, term_rename_eval, Fin.snoc_castSucc]
        exact congrArg (fun f => (σ j).eval M f) (funext fun k => by simp)
    rw [heq]

/-- Given `φ : Formula (n + 1)`, asserts that the last variable is the least witness of `φ`. -/
private def fLeast {n : ℕ} (φ : Formula (n + 1)) : Formula (n + 1) :=
  fAnd φ (.all (.imp (.less (.var (Fin.last (n + 1))) (.var (Fin.last n).castSucc))
    (fNot (φ.rename (Fin.lastCases (Fin.last (n + 1))
      (fun i => i.castSucc.castSucc))))))

private lemma fLeast_realize (M : Arithmetic.{u}) {n : ℕ} (φ : Formula (n + 1))
    (a : Fin n → M.Carrier) (x : M.Carrier) :
    (fLeast φ).Realize M (Fin.snoc a x) ↔
      φ.Realize M (Fin.snoc a x) ∧ ∀ y < x, ¬ φ.Realize M (Fin.snoc a y) := by
  simp only [fLeast, fAnd_realize, Formula.Realize, fNot_realize, formula_rename_realize,
    Term.eval, Fin.snoc_last, Fin.snoc_castSucc]
  refine and_congr_right fun _ => forall_congr' fun y => imp_congr_right fun _ => not_congr ?_
  have heq : Fin.snoc (Fin.snoc a x) y ∘
      Fin.lastCases (Fin.last (n + 1)) (fun i : Fin n => i.castSucc.castSucc) =
      Fin.snoc a y := by
    funext i
    refine Fin.lastCases ?_ ?_ i
    · simp
    · intro j
      simp
  rw [heq]

/-- Given `φ : Formula (n + 1)`, defines the total function returning the least witness of `φ`,
or `0` when no witness exists. -/
private def fFnGraph {n : ℕ} (φ : Formula (n + 1)) : Formula (n + 1) :=
  fOr (fLeast φ)
    (fAnd (fNot ((fEx φ).rename Fin.castSucc)) (.equal (.var (Fin.last n)) .zero))

private lemma fFnGraph_realize (M : Arithmetic.{u}) {n : ℕ} (φ : Formula (n + 1))
    (a : Fin n → M.Carrier) (x : M.Carrier) :
    (fFnGraph φ).Realize M (Fin.snoc a x) ↔
      (φ.Realize M (Fin.snoc a x) ∧ ∀ y < x, ¬ φ.Realize M (Fin.snoc a y)) ∨
      ((¬ ∃ y, φ.Realize M (Fin.snoc a y)) ∧ x = 0) := by
  simp only [fFnGraph, fOr_realize, fLeast_realize, fAnd_realize, fNot_realize,
    formula_rename_realize, fEx_realize, Formula.Realize, Term.eval, Fin.snoc_last]
  have heq : Fin.snoc a x ∘ (Fin.castSucc : Fin n → Fin (n + 1)) = a := by
    funext i
    simp
  rw [heq]

private lemma fFnGraph_unique (M : Arithmetic.{u}) {n : ℕ} (φ : Formula (n + 1))
    (a : Fin n → M.Carrier) {x₁ x₂ : M.Carrier}
    (h₁ : (fFnGraph φ).Realize M (Fin.snoc a x₁))
    (h₂ : (fFnGraph φ).Realize M (Fin.snoc a x₂)) : x₁ = x₂ := by
  rw [fFnGraph_realize] at h₁ h₂
  rcases h₁ with ⟨hp₁, hm₁⟩ | ⟨hne₁, rfl⟩ <;> rcases h₂ with ⟨hp₂, hm₂⟩ | ⟨hne₂, rfl⟩
  · rcases lt_trichotomy x₁ x₂ with hlt | heq | hgt
    · exact absurd hp₁ (hm₂ x₁ hlt)
    · exact heq
    · exact absurd hp₂ (hm₁ x₂ hgt)
  · exact absurd ⟨x₁, hp₁⟩ hne₂
  · exact absurd ⟨x₂, hp₂⟩ hne₁
  · rfl

private lemma snoc_zero_eq {α : Type*} (x : α) : Fin.snoc (![] : Fin 0 → α) x = ![x] := by
  funext i
  exact Fin.cases rfl (fun j => j.elim0) i

private lemma snoc_one_eq {α : Type*} (x y : α) : Fin.snoc ![x] y = ![x, y] := by
  funext i
  refine Fin.cases rfl (fun j => ?_) i
  exact Fin.cases rfl (fun k => k.elim0) j

private lemma snoc_two_eq {α : Type*} (x y z : α) : Fin.snoc ![x, y] z = ![x, y, z] := by
  funext i
  refine Fin.cases rfl (fun j => ?_) i
  refine Fin.cases rfl (fun k => ?_) j
  exact Fin.cases rfl (fun l => l.elim0) k

end Syntax

/-! ### Section 2: First-order properties of `ModelsPA` and elementary embeddings -/

section PABasics

private lemma isElementary_injective {M N : Arithmetic.{u}} {e : M.Carrier → N.Carrier}
    (he : IsElementary M N e) : Function.Injective e := by
  intro x y hxy
  have h := he 2 (.equal (.var 0) (.var 1)) ![x, y]
  exact h.mpr hxy

private lemma isElementary_strictMono {M N : Arithmetic.{u}} {e : M.Carrier → N.Carrier}
    (he : IsElementary M N e) : StrictMono e := by
  intro x y hxy
  exact (he 2 (.less (.var 0) (.var 1)) ![x, y]).mp hxy

private lemma isElementary_map_zero {M N : Arithmetic.{u}} {e : M.Carrier → N.Carrier}
    (he : IsElementary M N e) : e 0 = 0 :=
  (he 1 (.equal (.var 0) .zero) ![0]).mp rfl

private lemma isElementary_map_one {M N : Arithmetic.{u}} {e : M.Carrier → N.Carrier}
    (he : IsElementary M N e) : e 1 = 1 :=
  (he 1 (.equal (.var 0) .one) ![1]).mp rfl

private lemma isElementary_map_add {M N : Arithmetic.{u}} {e : M.Carrier → N.Carrier}
    (he : IsElementary M N e) (x y : M.Carrier) : e (x + y) = e x + e y :=
  (he 3 (.equal (.var 2) (.add (.var 0) (.var 1))) ![x, y, x + y]).mp rfl

private lemma isElementary_map_mul {M N : Arithmetic.{u}} {e : M.Carrier → N.Carrier}
    (he : IsElementary M N e) (x y : M.Carrier) : e (x * y) = e x * e y :=
  (he 3 (.equal (.var 2) (.mul (.var 0) (.var 1))) ![x, y, x * y]).mp rfl

private lemma isElementary_map_natCast {M N : Arithmetic.{u}} {e : M.Carrier → N.Carrier}
    (he : IsElementary M N e) : ∀ k : ℕ, e k = k
  | 0 => by simpa using isElementary_map_zero he
  | k + 1 => by
    simp [Nat.cast_succ, isElementary_map_add he, isElementary_map_natCast he k,
      isElementary_map_one he]

private lemma isElementary_le_iff {M N : Arithmetic.{u}} {e : M.Carrier → N.Carrier}
    (he : IsElementary M N e) {x y : M.Carrier} : e x ≤ e y ↔ x ≤ y :=
  (isElementary_strictMono he).le_iff_le

private lemma isElementary_lt_iff {M N : Arithmetic.{u}} {e : M.Carrier → N.Carrier}
    (he : IsElementary M N e) {x y : M.Carrier} : e x < e y ↔ x < y :=
  (isElementary_strictMono he).lt_iff_lt

private lemma isElementaryEnd_le_mem {M N : Arithmetic.{u}} {e : M.Carrier → N.Carrier}
    (he : IsElementaryEnd M N e) {x : M.Carrier} {y : N.Carrier} (hy : y ≤ e x) :
    y ∈ Set.range e := by
  rcases lt_or_eq_of_le hy with hlt | rfl
  · exact he.2 x y hlt
  · exact ⟨x, rfl⟩

private lemma modelsPA_eq_zero_or_succ {M : Arithmetic.{u}} (hM : ModelsPA M) (x : M.Carrier) :
    x = 0 ∨ ∃ z : M.Carrier, x = z + 1 := by
  let φ : Formula 1 :=
    fOr (.equal (.var 0) .zero) (fEx (.equal (.var 0) (.add (.var 1) .one)))
  have h0 : φ.Realize M (Fin.snoc ![] 0) := by
    simp [φ, Formula.Realize, Term.eval]
  have hstep : ∀ y, φ.Realize M (Fin.snoc ![] y) → φ.Realize M (Fin.snoc ![] (y + 1)) := by
    intro y _
    simp only [φ, fOr_realize, fEx_realize, Formula.Realize, Term.eval,
      snoc_zero_eq, snoc_one_eq]
    exact Or.inr ⟨y, rfl⟩
  have hx := hM.2.2 0 φ ![] h0 hstep x
  simpa [φ, Formula.Realize, Term.eval, snoc_zero_eq, snoc_one_eq] using hx

private lemma modelsPA_zero_le {M : Arithmetic.{u}} (hM : ModelsPA M) (x : M.Carrier) :
    (0 : M.Carrier) ≤ x := by
  rcases modelsPA_eq_zero_or_succ hM x with rfl | ⟨z, rfl⟩
  · exact le_rfl
  · exact le_of_lt ((hM.2.1 0 (z + 1)).mpr ⟨z, by rw [zero_add]⟩)

private lemma modelsPA_not_lt_zero {M : Arithmetic.{u}} (hM : ModelsPA M) (x : M.Carrier) :
    ¬ x < (0 : M.Carrier) :=
  not_lt_of_ge (modelsPA_zero_le hM x)

private lemma modelsPA_lt_succ_self {M : Arithmetic.{u}} (hM : ModelsPA M) (x : M.Carrier) :
    x < x + 1 :=
  (hM.2.1 x (x + 1)).mpr ⟨0, by rw [add_zero]⟩

private lemma modelsPA_lt_succ_iff {M : Arithmetic.{u}} (hM : ModelsPA M) (x y : M.Carrier) :
    x < y + 1 ↔ x ≤ y := by
  constructor
  · intro hxy
    by_contra hnot
    have hyx : y < x := lt_of_not_ge hnot
    obtain ⟨z, rfl⟩ := (hM.2.1 y x).mp hyx
    rcases modelsPA_eq_zero_or_succ hM z with rfl | ⟨w, rfl⟩
    · rw [add_zero] at hxy
      exact lt_irrefl _ hxy
    · have hlt : y + 1 < y + (w + 1) + 1 :=
        (hM.2.1 (y + 1) (y + (w + 1) + 1)).mpr
          ⟨w, by rw [← add_assoc y w 1, add_right_comm y w 1]⟩
      exact lt_asymm hxy hlt
  · intro hxy
    rcases lt_or_eq_of_le hxy with hlt | rfl
    · exact lt_trans hlt (modelsPA_lt_succ_self hM y)
    · exact modelsPA_lt_succ_self hM x

private lemma modelsPA_succ_le_iff {M : Arithmetic.{u}} (hM : ModelsPA M) (x y : M.Carrier) :
    x + 1 ≤ y ↔ x < y := by
  constructor
  · intro h
    exact lt_of_lt_of_le (modelsPA_lt_succ_self hM x) h
  · intro h
    obtain ⟨z, rfl⟩ := (hM.2.1 x y).mp h
    rcases modelsPA_eq_zero_or_succ hM z with rfl | ⟨w, rfl⟩
    · rw [add_zero]
    · exact le_of_lt ((hM.2.1 (x + 1) (x + (w + 1) + 1)).mpr
        ⟨w, by rw [← add_assoc x w 1, add_right_comm x w 1]⟩)

private lemma modelsPA_add_left_cancel {M : Arithmetic.{u}} (hM : ModelsPA M)
    {a b c : M.Carrier} (h : a + b = a + c) : b = c := by
  rcases lt_trichotomy b c with hlt | heq | hgt
  · obtain ⟨z, rfl⟩ := (hM.2.1 b c).mp hlt
    have hlt' : a + b < a + (b + z + 1) :=
      (hM.2.1 (a + b) (a + (b + z + 1))).mpr ⟨z, by simp only [add_assoc]⟩
    exact absurd h (ne_of_lt hlt')
  · exact heq
  · obtain ⟨z, rfl⟩ := (hM.2.1 c b).mp hgt
    have hlt' : a + c < a + (c + z + 1) :=
      (hM.2.1 (a + c) (a + (c + z + 1))).mpr ⟨z, by simp only [add_assoc]⟩
    exact absurd h.symm (ne_of_lt hlt')

private lemma modelsPA_two_mul_cancel {M : Arithmetic.{u}} (hM : ModelsPA M)
    {a b : M.Carrier} (h : 2 * a = 2 * b) : a = b := by
  have hident : ∀ x z : M.Carrier, 2 * (x + z + 1) = 2 * x + (2 * z + 1) + 1 := fun x z => by
    simp only [mul_add, mul_one, ← one_add_one_eq_two, add_assoc, add_left_comm]
  rcases lt_trichotomy a b with hlt | heq | hgt
  · obtain ⟨z, rfl⟩ := (hM.2.1 a b).mp hlt
    exact absurd h (ne_of_lt ((hM.2.1 _ _).mpr ⟨2 * z + 1, hident a z⟩))
  · exact heq
  · obtain ⟨z, rfl⟩ := (hM.2.1 b a).mp hgt
    exact absurd h.symm (ne_of_lt ((hM.2.1 _ _).mpr ⟨2 * z + 1, hident b z⟩))

/-- Parametric first-order least-number principle in any model of PA. -/
private lemma modelsPA_exists_least {M : Arithmetic.{u}} (hM : ModelsPA M)
    {n : ℕ} (φ : Formula (n + 1)) (a : Fin n → M.Carrier)
    (hex : ∃ x : M.Carrier, φ.Realize M (Fin.snoc a x)) :
    ∃ x : M.Carrier, φ.Realize M (Fin.snoc a x) ∧
      ∀ y < x, ¬ φ.Realize M (Fin.snoc a y) := by
  by_contra hno
  let ψ : Formula (n + 1) :=
    .all (.imp (.less (.var (Fin.last (n + 1))) (.var (Fin.last n).castSucc))
      (fNot (φ.rename (Fin.lastCases (Fin.last (n + 1))
        (fun i => i.castSucc.castSucc)))))
  have hψ : ∀ x : M.Carrier,
      ψ.Realize M (Fin.snoc a x) ↔ ∀ y < x, ¬ φ.Realize M (Fin.snoc a y) := by
    intro x
    simp only [ψ, Formula.Realize, fNot_realize, formula_rename_realize, Term.eval,
      Fin.snoc_last, Fin.snoc_castSucc]
    refine forall_congr' fun y => imp_congr_right fun _ => not_congr ?_
    have heq : Fin.snoc (Fin.snoc a x) y ∘
        Fin.lastCases (Fin.last (n + 1)) (fun i : Fin n => i.castSucc.castSucc) =
        Fin.snoc a y := by
      funext i
      exact Fin.lastCases (by simp) (fun j => by simp) i
    rw [heq]
  have h0 : ψ.Realize M (Fin.snoc a 0) :=
    (hψ 0).mpr fun y hy => absurd hy (modelsPA_not_lt_zero hM y)
  have hstep : ∀ x, ψ.Realize M (Fin.snoc a x) → ψ.Realize M (Fin.snoc a (x + 1)) := by
    intro x hx
    have hx' := (hψ x).mp hx
    refine (hψ (x + 1)).mpr fun y hy => ?_
    rw [modelsPA_lt_succ_iff hM] at hy
    rcases lt_or_eq_of_le hy with hlt | rfl
    · exact hx' y hlt
    · intro hφy
      exact hno ⟨y, hφy, hx'⟩
  obtain ⟨x₀, hx₀⟩ := hex
  exact ((hψ (x₀ + 1)).mp (hM.2.2 n ψ a h0 hstep (x₀ + 1))) x₀
    (modelsPA_lt_succ_self hM x₀) hx₀

private lemma modelsPA_fFnGraph_exists {M : Arithmetic.{u}} (hM : ModelsPA M)
    {n : ℕ} (φ : Formula (n + 1)) (a : Fin n → M.Carrier) :
    ∃ x : M.Carrier, (fFnGraph φ).Realize M (Fin.snoc a x) := by
  by_cases hex : ∃ y : M.Carrier, φ.Realize M (Fin.snoc a y)
  · obtain ⟨x, hx⟩ := modelsPA_exists_least hM φ a hex
    exact ⟨x, (fFnGraph_realize M φ a x).mpr (Or.inl hx)⟩
  · exact ⟨0, (fFnGraph_realize M φ a 0).mpr (Or.inr ⟨hex, rfl⟩)⟩

private def closeAll : ∀ k : ℕ, Formula k → Formula 0
  | 0, ψ => ψ
  | k + 1, ψ => closeAll k (.all ψ)

private lemma closeAll_realize (P : Arithmetic.{u}) :
    ∀ (k : ℕ) (ψ : Formula k),
      (closeAll k ψ).Realize P ![] ↔ ∀ b : Fin k → P.Carrier, ψ.Realize P b
  | 0, ψ => ⟨fun h b => by
      have hb : b = ![] := funext fun i => i.elim0
      exact hb ▸ h, fun h => h ![]⟩
  | k + 1, ψ => by
    simp only [closeAll, closeAll_realize P k, Formula.Realize]
    exact ⟨fun h b => Fin.snoc_init_self b ▸ h (Fin.init b) (b (Fin.last k)),
      fun h b x => h (Fin.snoc b x)⟩

universe w in
private lemma indBody_realize (P : Arithmetic.{w}) {n : ℕ} (φ : Formula (n + 1))
    (b : Fin n → P.Carrier) :
    let σ0 : Fin (n + 1) → Term n :=
      Fin.lastCases (motive := fun _ => Term n) .zero (fun i => .var i)
    let σS : Fin (n + 1) → Term (n + 1) :=
      Fin.lastCases (motive := fun _ => Term (n + 1))
        (.add (.var (Fin.last n)) .one) (fun i => .var i.castSucc)
    (Formula.imp (φ.subst σ0) (.imp (.all (.imp φ (φ.subst σS))) (.all φ))).Realize P b ↔
      (φ.Realize P (Fin.snoc b 0) →
        (∀ x, φ.Realize P (Fin.snoc b x) → φ.Realize P (Fin.snoc b (x + 1))) →
        ∀ x, φ.Realize P (Fin.snoc b x)) := by
  intro σ0 σS
  simp only [Formula.Realize, formula_subst_realize]
  have h1 : (fun i : Fin (n + 1) => (σ0 i).eval P b) = Fin.snoc b 0 := by
    funext i
    exact Fin.lastCases (by simp [σ0, Term.eval]) (fun j => by simp [σ0, Term.eval]) i
  have h2 : ∀ x : P.Carrier,
      (fun i : Fin (n + 1) => (σS i).eval P (Fin.snoc b x)) = Fin.snoc b (x + 1) := by
    intro x
    funext i
    exact Fin.lastCases (by simp [σS, Term.eval]) (fun j => by simp [σS, Term.eval]) i
  simp only [h1, h2]

universe v in
private lemma modelsPA_of_elem_equiv {M : Arithmetic.{u}} {N : Arithmetic.{v}} (hM : ModelsPA M)
    (heq : ∀ φ : Formula 0, φ.Realize M ![] ↔ Formula.Realize N φ ![]) : ModelsPA N := by
  refine ⟨(heq (fNot (.equal .zero .one))).mp hM.1, ?_, fun n φ => ?_⟩
  · let θ : Formula 0 :=
      .all (.all (fIff (.less (.var 0) (.var 1))
        (fEx (.equal (.var 1) (.add (.add (.var 0) (.var 2)) .one)))))
    have hθM : θ.Realize M ![] := fun x y => by
      simpa [Formula.Realize, Term.eval, snoc_zero_eq, snoc_one_eq, snoc_two_eq] using hM.2.1 x y
    have hθN := (heq θ).mp hθM
    exact fun x y => by
      simpa [Formula.Realize, Term.eval, snoc_zero_eq, snoc_one_eq, snoc_two_eq] using hθN x y
  · let σ0 : Fin (n + 1) → Term n :=
      Fin.lastCases (motive := fun _ => Term n) .zero (fun i => .var i)
    let σS : Fin (n + 1) → Term (n + 1) :=
      Fin.lastCases (motive := fun _ => Term (n + 1))
        (.add (.var (Fin.last n)) .one) (fun i => .var i.castSucc)
    let indBody : Formula n :=
      .imp (φ.subst σ0) (.imp (.all (.imp φ (φ.subst σS))) (.all φ))
    have hM_ind : (closeAll n indBody).Realize M ![] :=
      (closeAll_realize M n _).mpr fun b => (indBody_realize M φ b).mpr (hM.2.2 n φ b)
    have hN_ind := (closeAll_realize N n _).mp ((heq _).mp hM_ind)
    exact fun b => (indBody_realize N φ b).mp (hN_ind b)

private lemma modelsPA_of_isElementary {M N : Arithmetic.{u}} (hM : ModelsPA M)
    {e : M.Carrier → N.Carrier} (he : IsElementary M N e) : ModelsPA N :=
  modelsPA_of_elem_equiv hM fun φ => by
    have h := he 0 φ ![]
    have hcomp : e ∘ (![] : Fin 0 → M.Carrier) = ![] := by
      funext i
      exact i.elim0
    rwa [hcomp] at h

private lemma modelsPA_of_isElementary_symm {M N : Arithmetic.{u}} (hN : ModelsPA N)
    {e : M.Carrier → N.Carrier} (he : IsElementary M N e) : ModelsPA M :=
  modelsPA_of_elem_equiv hN fun φ => by
    have h := (he 0 φ ![]).symm
    have hcomp : e ∘ (![] : Fin 0 → M.Carrier) = ![] := by
      funext i
      exact i.elim0
    rwa [hcomp] at h

private lemma codedSets_mono_of_isElementary {M A B : Arithmetic.{u}}
    {i : M.Carrier → A.Carrier} {j : M.Carrier → B.Carrier}
    {k : B.Carrier → A.Carrier} (hk : IsElementary B A k) (hkj : k ∘ j = i) :
    codedSets M B j ⊆ codedSets M A i := by
  rintro P ⟨Q, ⟨n, φ, b, -, hQ⟩, rfl⟩
  refine ⟨{x : A.Carrier | φ.Realize A (Fin.snoc (k ∘ b) x)},
    ⟨n, φ, k ∘ b, fun _ => trivial, fun _ => Iff.rfl⟩, ?_⟩
  ext m
  change φ.Realize A (Fin.snoc (k ∘ b) (i m)) ↔ j m ∈ Q
  rw [hQ]
  have hkm : i m = k (j m) := (congr_fun hkj m).symm
  rw [hkm]
  have hsnoc : Fin.snoc (k ∘ b) (k (j m)) = k ∘ Fin.snoc b (j m) := by
    funext l
    exact Fin.lastCases (by simp) (fun r => by simp) l
  rw [hsnoc]
  exact (hk (n + 1) φ (Fin.snoc b (j m))).symm

end PABasics

/-! ### Section 3: Definable closure elementary submodels -/

section DclSubmodel

private def IsSingletonDef (N : Arithmetic.{u}) (S : Set N.Carrier) (x : N.Carrier) : Prop :=
  DefinableOver N S {x}

private lemma isSingletonDef_mem {N : Arithmetic.{u}} {S : Set N.Carrier} {x : N.Carrier}
    (hx : x ∈ S) : IsSingletonDef N S x :=
  ⟨1, .equal (.var 1) (.var 0), ![x], fun i => Fin.cases hx (fun j => j.elim0) i, fun y => by
    simp [Formula.Realize, Term.eval]⟩

private lemma isSingletonDef_zero (N : Arithmetic.{u}) (S : Set N.Carrier) :
    IsSingletonDef N S 0 :=
  ⟨0, .equal (.var 0) .zero, ![], fun i => i.elim0, fun y => by
    simp [Formula.Realize, Term.eval]⟩

private lemma isSingletonDef_one (N : Arithmetic.{u}) (S : Set N.Carrier) :
    IsSingletonDef N S 1 :=
  ⟨0, .equal (.var 0) .one, ![], fun i => i.elim0, fun y => by
    simp [Formula.Realize, Term.eval]⟩

private lemma isSingletonDef_binop {N : Arithmetic.{u}} {S : Set N.Carrier}
    {x₁ x₂ : N.Carrier} (h₁ : IsSingletonDef N S x₁) (h₂ : IsSingletonDef N S x₂)
    (op : Term 2) (z : N.Carrier) (hz : z = op.eval N ![x₁, x₂]) :
    IsSingletonDef N S z := by
  obtain ⟨n₁, φ₁, a₁, ha₁, hφ₁⟩ := h₁
  obtain ⟨n₂, φ₂, a₂, ha₂, hφ₂⟩ := h₂
  let p : Fin (n₁ + n₂) → N.Carrier := Fin.addCases a₁ a₂
  have hp : ∀ i, p i ∈ S := fun i =>
    Fin.addCases (motive := fun j => p j ∈ S)
      (fun j => by simpa [p] using ha₁ j) (fun j => by simpa [p] using ha₂ j) i
  let ρ₁ : Fin (n₁ + 1) → Fin (n₁ + n₂ + 1 + 1 + 1) :=
    Fin.lastCases (Fin.last (n₁ + n₂ + 1)).castSucc
      (fun i => (Fin.castAdd n₂ i).castSucc.castSucc.castSucc)
  let ρ₂ : Fin (n₂ + 1) → Fin (n₁ + n₂ + 1 + 1 + 1) :=
    Fin.lastCases (Fin.last (n₁ + n₂ + 1 + 1))
      (fun i => (Fin.natAdd n₁ i).castSucc.castSucc.castSucc)
  let σop : Fin 2 → Term (n₁ + n₂ + 1 + 1 + 1) :=
    ![.var (Fin.last (n₁ + n₂ + 1)).castSucc, .var (Fin.last (n₁ + n₂ + 1 + 1))]
  let body : Formula (n₁ + n₂ + 1 + 1 + 1) :=
    fAnd (φ₁.rename ρ₁) (fAnd (φ₂.rename ρ₂)
      (.equal (.var (Fin.last (n₁ + n₂)).castSucc.castSucc) (op.subst σop)))
  refine ⟨n₁ + n₂, fEx (fEx body), p, hp, fun w => ?_⟩
  simp only [Set.mem_singleton_iff, fEx_realize, body, fAnd_realize, formula_rename_realize,
    Formula.Realize, Term.eval, term_subst_eval, Fin.snoc_castSucc, Fin.snoc_last]
  have hc₁ : ∀ u v : N.Carrier,
      Fin.snoc (Fin.snoc (Fin.snoc p w) u) v ∘ ρ₁ = Fin.snoc a₁ u := by
    intro u v
    funext i
    exact Fin.lastCases (by simp [ρ₁]) (fun j => by simp [ρ₁, p]) i
  have hc₂ : ∀ u v : N.Carrier,
      Fin.snoc (Fin.snoc (Fin.snoc p w) u) v ∘ ρ₂ = Fin.snoc a₂ v := by
    intro u v
    funext i
    refine Fin.lastCases (by simp [ρ₂]) (fun j => ?_) i
    simp only [Function.comp_apply, ρ₂, Fin.lastCases_castSucc, Fin.snoc_castSucc]
    exact Fin.addCases_right j
  have hcop : ∀ u v : N.Carrier,
      (fun i : Fin 2 => (σop i).eval N (Fin.snoc (Fin.snoc (Fin.snoc p w) u) v)) = ![u, v] := by
    intro u v
    funext i
    refine Fin.cases (by simp [σop, Term.eval]) (fun j => ?_) i
    exact Fin.cases (by simp [σop, Term.eval]) (fun k => k.elim0) j
  simp only [hc₁, hc₂, hcop, ← hφ₁, ← hφ₂, Set.mem_singleton_iff]
  constructor
  · rintro rfl
    exact ⟨x₁, x₂, rfl, rfl, hz⟩
  · rintro ⟨u, v, rfl, rfl, hw⟩
    exact hw.trans hz.symm

private lemma isSingletonDef_add {N : Arithmetic.{u}} {S : Set N.Carrier}
    {x₁ x₂ : N.Carrier} (h₁ : IsSingletonDef N S x₁) (h₂ : IsSingletonDef N S x₂) :
    IsSingletonDef N S (x₁ + x₂) :=
  isSingletonDef_binop h₁ h₂ (.add (.var 0) (.var 1)) (x₁ + x₂) rfl

private lemma isSingletonDef_mul {N : Arithmetic.{u}} {S : Set N.Carrier}
    {x₁ x₂ : N.Carrier} (h₁ : IsSingletonDef N S x₁) (h₂ : IsSingletonDef N S x₂) :
    IsSingletonDef N S (x₁ * x₂) :=
  isSingletonDef_binop h₁ h₂ (.mul (.var 0) (.var 1)) (x₁ * x₂) rfl

private lemma isSingletonDef_aux {N : Arithmetic.{u}} {S : Set N.Carrier} :
    ∀ (k : ℕ) {m : ℕ} (ψ : Formula (m + k + 1)) (s : Fin m → N.Carrier),
      (∀ i, s i ∈ S) → ∀ (r : Fin k → N.Carrier),
      (∀ i, IsSingletonDef N S (r i)) → ∀ (z : N.Carrier),
      (∀ w : N.Carrier, w = z ↔ ψ.Realize N (Fin.snoc (Fin.addCases s r) w)) →
      IsSingletonDef N S z
  | 0, m, ψ, s, hs, r, _, z, hz => by
    refine ⟨m, ψ.rename (Fin.lastCases (Fin.last m) (fun i => (Fin.castAdd 0 i).castSucc)),
      s, hs, fun w => ?_⟩
    simp only [Set.mem_singleton_iff, formula_rename_realize]
    rw [hz w]
    refine iff_of_eq (congrArg (ψ.Realize N) (funext fun i => ?_))
    refine Fin.lastCases (by simp) (fun j => ?_) i
    simp only [Fin.snoc_castSucc, Function.comp_apply, Fin.lastCases_castSucc]
    exact Fin.addCases_left j
  | k + 1, m, ψ, s, hs, r, hr, z, hz => by
    obtain ⟨m', φ, a, ha, hφ⟩ := hr (Fin.last k)
    let r' : Fin k → N.Carrier := Fin.init r
    have hr' : ∀ i : Fin k, IsSingletonDef N S (r' i) := fun i => hr i.castSucc
    let s' : Fin (m + m') → N.Carrier := Fin.addCases s a
    have hs' : ∀ i : Fin (m + m'), s' i ∈ S := fun i =>
      Fin.addCases (motive := fun j => s' j ∈ S)
        (fun j => by simpa [s'] using hs j) (fun j => by simpa [s'] using ha j) i
    let ρφ : Fin (m' + 1) → Fin (m + m' + k + 1 + 1) :=
      Fin.lastCases (Fin.last (m + m' + k + 1))
        (fun i => (Fin.castAdd k (Fin.natAdd m i)).castSucc.castSucc)
    let ρψ : Fin (m + (k + 1) + 1) → Fin (m + m' + k + 1 + 1) :=
      Fin.lastCases (Fin.last (m + m' + k)).castSucc
        (Fin.addCases
          (fun i => (Fin.castAdd k (Fin.castAdd m' i)).castSucc.castSucc)
          (Fin.lastCases (Fin.last (m + m' + k + 1))
            (fun i => (Fin.natAdd (m + m') i).castSucc.castSucc)))
    let ψ' : Formula (m + m' + k + 1) := fEx (fAnd (φ.rename ρφ) (ψ.rename ρψ))
    refine isSingletonDef_aux k ψ' s' hs' r' hr' z fun w => ?_
    simp only [ψ', fEx_realize, fAnd_realize, formula_rename_realize]
    have hcφ : ∀ u : N.Carrier,
        Fin.snoc (Fin.snoc (Fin.addCases s' r') w) u ∘ ρφ = Fin.snoc a u := fun u => by
      funext i
      refine Fin.lastCases (by simp [ρφ]) (fun j => ?_) i
      simp only [Function.comp_apply, ρφ, Fin.lastCases_castSucc, Fin.snoc_castSucc,
        Fin.addCases_left]
      exact Fin.addCases_right j
    have hcψ : ∀ u : N.Carrier,
        Fin.snoc (Fin.snoc (Fin.addCases s' r') w) u ∘ ρψ =
          Fin.snoc (Fin.addCases s (Fin.snoc r' u)) w := fun u => by
      funext i
      refine Fin.lastCases (by simp [ρψ]) (fun j => ?_) i
      simp only [Function.comp_apply, ρψ, Fin.lastCases_castSucc, Fin.snoc_castSucc]
      refine Fin.addCases (fun l => ?_) (fun l => ?_) j
      · simp only [Fin.addCases_left, Fin.snoc_castSucc]
        exact Fin.addCases_left l
      · simp only [Fin.addCases_right]
        refine Fin.lastCases (by simp) (fun q => ?_) l
        simp only [Fin.lastCases_castSucc, Fin.snoc_castSucc]
        exact Fin.addCases_right q
    simp only [hcφ, hcψ, ← hφ, Set.mem_singleton_iff, exists_eq_left]
    have hr_eq : Fin.snoc r' (r (Fin.last k)) = r := Fin.snoc_init_self r
    rw [hr_eq]
    exact hz w

/-- Given a formula `ψ : Formula (k + 1)` and `k` singleton-definable elements over `S`,
any element uniquely characterized by `ψ` on those elements is also singleton-definable over `S`. -/
private lemma isSingletonDef_of_unique_formula {N : Arithmetic.{u}} {S : Set N.Carrier}
    {k : ℕ} (ψ : Formula (k + 1)) (r : Fin k → N.Carrier)
    (hr : ∀ i, IsSingletonDef N S (r i)) (z : N.Carrier)
    (hz : ∀ w : N.Carrier, w = z ↔ ψ.Realize N (Fin.snoc r w)) :
    IsSingletonDef N S z := by
  let ψ₀ : Formula (0 + k + 1) :=
    ψ.rename (Fin.lastCases (Fin.last (0 + k)) (fun i => (Fin.natAdd 0 i).castSucc))
  refine isSingletonDef_aux k ψ₀ ![] (fun i => i.elim0) r hr z fun w => ?_
  rw [hz w]
  simp only [ψ₀, formula_rename_realize]
  refine iff_of_eq (congrArg (ψ.Realize N) (funext fun i => ?_))
  refine Fin.lastCases (by simp) (fun j => ?_) i
  simp only [Fin.snoc_castSucc, Function.comp_apply, Fin.lastCases_castSucc]
  exact (Fin.addCases_right (motive := fun _ => N.Carrier) (left := ![]) (right := r) j).symm

private abbrev DclCarrier (N : Arithmetic.{u}) (S : Set N.Carrier) : Type u :=
  {x : N.Carrier // IsSingletonDef N S x}

private def dclNsmul (N : Arithmetic.{u}) (S : Set N.Carrier) :
    ℕ → DclCarrier N S → DclCarrier N S
  | 0, _ => ⟨0, isSingletonDef_zero N S⟩
  | k + 1, x => ⟨(dclNsmul N S k x).1 + x.1, isSingletonDef_add (dclNsmul N S k x).2 x.2⟩

private def dclNpow (N : Arithmetic.{u}) (S : Set N.Carrier) :
    ℕ → DclCarrier N S → DclCarrier N S
  | 0, _ => ⟨1, isSingletonDef_one N S⟩
  | k + 1, x => ⟨(dclNpow N S k x).1 * x.1, isSingletonDef_mul (dclNpow N S k x).2 x.2⟩

private abbrev dclCommSemiring (N : Arithmetic.{u}) (S : Set N.Carrier) :
    CommSemiring (DclCarrier N S) where
  zero := ⟨0, isSingletonDef_zero N S⟩
  one := ⟨1, isSingletonDef_one N S⟩
  add x y := ⟨x.1 + y.1, isSingletonDef_add x.2 y.2⟩
  mul x y := ⟨x.1 * y.1, isSingletonDef_mul x.2 y.2⟩
  add_assoc x y z := Subtype.ext (add_assoc x.1 y.1 z.1)
  zero_add x := Subtype.ext (zero_add x.1)
  add_zero x := Subtype.ext (add_zero x.1)
  nsmul := dclNsmul N S
  nsmul_zero _ := rfl
  nsmul_succ _ _ := rfl
  add_comm x y := Subtype.ext (add_comm x.1 y.1)
  left_distrib x y z := Subtype.ext (left_distrib x.1 y.1 z.1)
  right_distrib x y z := Subtype.ext (right_distrib x.1 y.1 z.1)
  zero_mul x := Subtype.ext (zero_mul x.1)
  mul_zero x := Subtype.ext (mul_zero x.1)
  mul_assoc x y z := Subtype.ext (mul_assoc x.1 y.1 z.1)
  one_mul x := Subtype.ext (one_mul x.1)
  mul_one x := Subtype.ext (mul_one x.1)
  npow := dclNpow N S
  npow_zero _ := rfl
  npow_succ _ _ := rfl
  mul_comm x y := Subtype.ext (mul_comm x.1 y.1)

private noncomputable abbrev dclLinearOrder (N : Arithmetic.{u}) (S : Set N.Carrier) :
    LinearOrder (DclCarrier N S) :=
  letI := Classical.decRel (fun x y : N.Carrier => x ≤ y)
  letI := Classical.decRel (fun x y : N.Carrier => x < y)
  letI := Classical.typeDecidableEq N.Carrier
  LinearOrder.lift' (Subtype.val : DclCarrier N S → N.Carrier) Subtype.val_injective

/-- The definable closure of `S` inside a model `N` of PA. -/
private noncomputable abbrev dclArith (N : Arithmetic.{u}) (S : Set N.Carrier) : Arithmetic.{u} where
  Carrier := DclCarrier N S
  semiring := dclCommSemiring N S
  order := dclLinearOrder N S

private lemma dcl_term_eval (N : Arithmetic.{u}) (S : Set N.Carrier) {n : ℕ}
    (a : Fin n → (dclArith N S).Carrier) :
    ∀ t : Term n, (t.eval (dclArith N S) a).1 = t.eval N (Subtype.val ∘ a)
  | .var _ => rfl
  | .zero => rfl
  | .one => rfl
  | .add s t => congrArg₂ (· + ·) (dcl_term_eval N S a s) (dcl_term_eval N S a t)
  | .mul s t => congrArg₂ (· * ·) (dcl_term_eval N S a s) (dcl_term_eval N S a t)

/-- Tarski--Vaught test for `dclArith N S`: the inclusion into `N` is elementary whenever `N`
models PA. -/
private lemma dcl_isElementary {N : Arithmetic.{u}} (hN : ModelsPA N) (S : Set N.Carrier) :
    IsElementary (dclArith N S) N Subtype.val := by
  intro n φ
  induction φ with
  | falsum => intro _; exact Iff.rfl
  | equal s t =>
    intro a
    change s.eval (dclArith N S) a = t.eval (dclArith N S) a ↔
      s.eval N (Subtype.val ∘ a) = t.eval N (Subtype.val ∘ a)
    rw [← dcl_term_eval N S a s, ← dcl_term_eval N S a t]
    exact Subtype.ext_iff
  | less s t =>
    intro a
    change (s.eval (dclArith N S) a).1 < (t.eval (dclArith N S) a).1 ↔
      s.eval N (Subtype.val ∘ a) < t.eval N (Subtype.val ∘ a)
    rw [dcl_term_eval N S a s, dcl_term_eval N S a t]
  | imp φ ψ ihφ ihψ =>
    intro a
    simp only [Formula.Realize, ihφ a, ihψ a]
  | @all k φ ih =>
    intro a
    simp only [Formula.Realize]
    constructor
    · intro h x
      by_contra hnot
      obtain ⟨w, hw, hmin⟩ := modelsPA_exists_least hN (fNot φ) (Subtype.val ∘ a) ⟨x, hnot⟩
      have hw_def : IsSingletonDef N S w := by
        refine isSingletonDef_of_unique_formula (fLeast (fNot φ)) (Subtype.val ∘ a)
          (fun i => (a i).2) w fun y => ?_
        rw [fLeast_realize]
        constructor
        · rintro rfl
          exact ⟨hw, hmin⟩
        · rintro ⟨hy, hymin⟩
          rcases lt_trichotomy y w with hlt | heq | hgt
          · exact absurd hy (hmin y hlt)
          · exact heq
          · exact absurd hw (hymin w hgt)
      have hsub := (ih (Fin.snoc a ⟨w, hw_def⟩)).mp (h ⟨w, hw_def⟩)
      have hsnoc : (Subtype.val : DclCarrier N S → N.Carrier) ∘ Fin.snoc a ⟨w, hw_def⟩ =
          Fin.snoc (Subtype.val ∘ a) w := by
        funext i
        exact Fin.lastCases (by simp) (fun j => by simp) i
      rw [hsnoc] at hsub
      exact hw hsub
    · intro h x
      have hsnoc : (Subtype.val : DclCarrier N S → N.Carrier) ∘ Fin.snoc a x =
          Fin.snoc (Subtype.val ∘ a) x.1 := by
        funext i
        exact Fin.lastCases (by simp) (fun j => by simp) i
      exact (ih (Fin.snoc a x)).mpr (hsnoc.symm ▸ h x.1)

private lemma dcl_definableOver_self {N : Arithmetic.{u}} (hN : ModelsPA N) (S : Set N.Carrier)
    (x : (dclArith N S).Carrier) :
    DefinableOver (dclArith N S) {y : (dclArith N S).Carrier | y.1 ∈ S} {x} := by
  obtain ⟨n, φ, a, ha, hφ⟩ := x.2
  let a' : Fin n → (dclArith N S).Carrier := fun i => ⟨a i, isSingletonDef_mem (ha i)⟩
  refine ⟨n, φ, a', fun i => ha i, fun y => ?_⟩
  simp only [Set.mem_singleton_iff]
  have helem := dcl_isElementary hN S (n + 1) φ (Fin.snoc a' y)
  have hsnoc : (Subtype.val : DclCarrier N S → N.Carrier) ∘ Fin.snoc a' y =
      Fin.snoc a y.1 := by
    funext i
    exact Fin.lastCases (by simp) (fun j => by simp [a']) i
  rw [hsnoc] at helem
  rw [helem, ← hφ y.1, Set.mem_singleton_iff, Subtype.ext_iff]

end DclSubmodel

/-! ### Section 4: The standard model `ℕ` and the definable binary tree `(ℕ, ≺)` -/

section BinaryTree

private abbrev natArith : Arithmetic.{0} where
  Carrier := ℕ
  semiring := inferInstance
  order := inferInstance

private lemma modelsPA_natArith : ModelsPA natArith := by
  refine ⟨Nat.zero_ne_one, fun (x y : ℕ) => ?_, fun n φ a h0 hstep x => ?_⟩
  · constructor
    · intro (h : x < y)
      refine ⟨y - x - 1, ?_⟩
      change y = x + (y - x - 1) + 1
      omega
    · rintro ⟨z : ℕ, rfl⟩
      exact Nat.lt_succ_of_le (Nat.le_add_right x z)
  · induction x with
    | zero => exact h0
    | succ k ih => exact hstep k ih

/-- `isPow2F(w)` expresses in `(0, 1, +, *, <)` that `w` is a power of `2`:
`1 ≤ w ∧ ∀ d, (∃ q, w = d * q) → (d = 1 ∨ ∃ k, d = 2 * k)`. -/
private def isPow2F : Formula 1 :=
  fAnd (fLe .one (.var 0))
    (.all (.imp (fEx (.equal (.var 0) (.mul (.var 1) (.var 2))))
      (fOr (.equal (.var 1) .one) (fEx (.equal (.var 1) (.mul tTwo (.var 2)))))))

private lemma isPow2F_realize_nat (w : ℕ) :
    isPow2F.Realize natArith ![w] ↔ ∃ k : ℕ, w = 2 ^ k := by
  have hiff : isPow2F.Realize natArith ![w] ↔
      1 ≤ w ∧ ∀ d : ℕ, (∃ q : ℕ, w = d * q) → (d = 1 ∨ ∃ k : ℕ, d = 2 * k) := by
    simp only [isPow2F, fAnd_realize, fLe_realize, Formula.Realize, fEx_realize, fOr_realize,
      Term.eval, tTwo_eval]
    exact Iff.rfl
  rw [hiff]
  clear hiff
  constructor
  · rintro ⟨hw, hdiv⟩
    induction w using Nat.strongRecOn with
    | ind m ih =>
      rcases eq_or_lt_of_le hw with rfl | _
      · exact ⟨0, rfl⟩
      · rcases hdiv m ⟨1, (mul_one m).symm⟩ with rfl | ⟨k, rfl⟩
        · exact ⟨0, rfl⟩
        · have hk1 : 1 ≤ k := by omega
          have hkl : k < 2 * k := by omega
          have hkdiv : ∀ d : ℕ, (∃ q : ℕ, k = d * q) → (d = 1 ∨ ∃ r : ℕ, d = 2 * r) := by
            intro d ⟨q, hq⟩
            exact hdiv d ⟨2 * q, by rw [hq, ← mul_assoc, mul_comm 2 d, mul_assoc]⟩
          obtain ⟨e, rfl⟩ := ih k hkl hk1 hkdiv
          exact ⟨e + 1, by rw [pow_succ']⟩
  · rintro ⟨k, rfl⟩
    refine ⟨Nat.one_le_two_pow, ?_⟩
    induction k with
    | zero =>
      intro d ⟨q, hq⟩
      exact Or.inl (Nat.eq_one_of_mul_eq_one_right hq.symm)
    | succ k ih =>
      intro d ⟨q, hq⟩
      rcases eq_or_ne (d % 2) 0 with hde | hdo
      · exact Or.inr ⟨d / 2, by omega⟩
      · obtain ⟨r, rfl⟩ : ∃ r : ℕ, d = 2 * r + 1 := ⟨d / 2, by omega⟩
        have hqeven : ∃ q' : ℕ, q = 2 * q' := by
          have hmod : ((2 * r + 1) * q) % 2 = 0 := by
            rw [← hq, pow_succ']
            omega
          rcases eq_or_ne (q % 2) 0 with hqe | hqo
          · exact ⟨q / 2, by omega⟩
          · exfalso
            have hq1 : q = 2 * (q / 2) + 1 := by omega
            rw [hq1] at hmod
            have hodd : ((2 * r + 1) * (2 * (q / 2) + 1)) % 2 = 1 := by
              rw [Nat.mul_mod, Nat.mul_add_mod_self_left, Nat.mul_add_mod_self_left]
            omega
        obtain ⟨q', rfl⟩ := hqeven
        have hq' : 2 ^ k = (2 * r + 1) * q' := by
          have : 2 * 2 ^ k = 2 * ((2 * r + 1) * q') := by
            calc 2 * 2 ^ k = 2 ^ (k + 1) := (pow_succ' 2 k).symm
              _ = (2 * r + 1) * (2 * q') := hq
              _ = 2 * ((2 * r + 1) * q') := by
                rw [← mul_assoc, mul_comm (2 * r + 1) 2, mul_assoc]
          exact Nat.eq_of_mul_eq_mul_left (by omega) this
        rcases ih (2 * r + 1) ⟨q', hq'⟩ with h1 | ⟨t, ht⟩
        · exact Or.inl h1
        · omega

/-- Strict prefix order on the complete binary tree encoded by `ℕ`:
`TreeLt s t` holds iff `t + 1 = (s + 1) * 2^k + r` for some `k ≥ 1` and `r < 2^k`. -/
private def TreeLt (s t : ℕ) : Prop :=
  ∃ k : ℕ, 0 < k ∧ ∃ r : ℕ, r < 2 ^ k ∧ t + 1 = (s + 1) * 2 ^ k + r

private def TreeLe (s t : ℕ) : Prop := s = t ∨ TreeLt s t

/-- First-order formula `treeLtF(s, t)` defining `TreeLt s t` in `natArith`. -/
private def treeLtF : Formula 2 :=
  fEx (fEx (fAnd (isPow2F.rename ![2])
    (fAnd (.less .one (.var 2))
      (fAnd (.less (.var 3) (.var 2))
        (.equal (.add (.var 1) .one)
          (.add (.mul (.add (.var 0) .one) (.var 2)) (.var 3)))))))

private def treeLeF : Formula 2 := fOr (.equal (.var 0) (.var 1)) treeLtF

private lemma treeLtF_realize_nat (s t : ℕ) :
    treeLtF.Realize natArith ![s, t] ↔ TreeLt s t := by
  simp only [treeLtF, fEx_realize, fAnd_realize, formula_rename_realize, Formula.Realize,
    Term.eval]
  have hpow : ∀ w r : ℕ,
      isPow2F.Realize natArith (Fin.snoc (Fin.snoc ![s, t] w) r ∘ (![2] : Fin 1 → Fin 4)) ↔
        ∃ k : ℕ, w = 2 ^ k := fun w r => by
    have hsub : Fin.snoc (Fin.snoc (![s, t] : Fin 2 → natArith.Carrier) w) r ∘
        (![2] : Fin 1 → Fin 4) = ![w] := funext fun i => Fin.cases rfl (fun j => j.elim0) i
    rw [hsub, isPow2F_realize_nat]
  constructor
  · rintro ⟨w, r, hpw, h1w, hrw, heq⟩
    obtain ⟨k, rfl⟩ := (hpow w r).mp hpw
    have hk : 0 < k := by
      rcases k with _ | k
      · exact absurd h1w (lt_irrefl 1)
      · omega
    exact ⟨k, hk, r, hrw, heq⟩
  · rintro ⟨k, hk, r, hr, heq⟩
    have h1w : (1 : ℕ) < 2 ^ k := Nat.one_lt_two_pow (Nat.ne_of_gt hk)
    exact ⟨2 ^ k, r, (hpow (2 ^ k) r).mpr ⟨k, rfl⟩, h1w, hr, heq⟩

private lemma treeLeF_realize_nat (s t : ℕ) :
    treeLeF.Realize natArith ![s, t] ↔ TreeLe s t := by
  simp only [treeLeF, fOr_realize, Formula.Realize, Term.eval]
  exact or_congr Iff.rfl (treeLtF_realize_nat s t)

private lemma treeLe_iff (s t : ℕ) :
    TreeLe s t ↔ ∃ k r : ℕ, r < 2 ^ k ∧ t + 1 = (s + 1) * 2 ^ k + r := by
  constructor
  · rintro (rfl | ⟨k, -, r, hr, heq⟩)
    · exact ⟨0, 0, by omega, by simp⟩
    · exact ⟨k, r, hr, heq⟩
  · rintro ⟨k, r, hr, heq⟩
    rcases k with _ | k
    · have hr0 : r = 0 := by omega
      subst hr0
      simp only [pow_zero, mul_one, add_zero] at heq
      exact Or.inl (by omega)
    · exact Or.inr ⟨k + 1, by omega, r, hr, heq⟩

private lemma treeLt_imp_lt {s t : ℕ} (h : TreeLt s t) : s < t := by
  obtain ⟨k, hk, r, -, heq⟩ := h
  have h2 : 2 ≤ 2 ^ k := by
    calc 2 = 2 ^ 1 := (pow_one 2).symm
      _ ≤ 2 ^ k := Nat.pow_le_pow_right (by omega) hk
  have : (s + 1) * 2 ≤ (s + 1) * 2 ^ k := Nat.mul_le_mul_left (s + 1) h2
  omega

private lemma treeLe_imp_le {s t : ℕ} (h : TreeLe s t) : s ≤ t := by
  rcases h with rfl | hlt
  · exact le_rfl
  · exact le_of_lt (treeLt_imp_lt hlt)

private lemma treeLt_trans {a b c : ℕ} (hab : TreeLt a b) (hbc : TreeLt b c) : TreeLt a c := by
  obtain ⟨k₁, hk₁, r₁, hr₁, h₁⟩ := hab
  obtain ⟨k₂, hk₂, r₂, hr₂, h₂⟩ := hbc
  refine ⟨k₁ + k₂, by omega, r₁ * 2 ^ k₂ + r₂, ?_, ?_⟩
  · have : r₁ + 1 ≤ 2 ^ k₁ := hr₁
    calc r₁ * 2 ^ k₂ + r₂ < r₁ * 2 ^ k₂ + 2 ^ k₂ := by omega
      _ = (r₁ + 1) * 2 ^ k₂ := by rw [add_one_mul]
      _ ≤ 2 ^ k₁ * 2 ^ k₂ := Nat.mul_le_mul_right _ this
      _ = 2 ^ (k₁ + k₂) := (pow_add 2 k₁ k₂).symm
  · rw [h₂, h₁, pow_add, add_mul, mul_assoc, add_assoc]

private lemma treeLe_treeLt_trans {a b c : ℕ} (hab : TreeLe a b) (hbc : TreeLt b c) :
    TreeLt a c := by
  rcases hab with rfl | hlt
  · exact hbc
  · exact treeLt_trans hlt hbc

private lemma treeLt_treeLe_trans {a b c : ℕ} (hab : TreeLt a b) (hbc : TreeLe b c) :
    TreeLt a c := by
  rcases hbc with rfl | hlt
  · exact hab
  · exact treeLt_trans hab hlt

private lemma treeLe_trans {a b c : ℕ} (hab : TreeLe a b) (hbc : TreeLe b c) : TreeLe a c := by
  rcases hab with rfl | hlt
  · exact hbc
  · exact Or.inr (treeLt_treeLe_trans hlt hbc)

private lemma treeLe_refl (a : ℕ) : TreeLe a a := Or.inl rfl

private lemma treeLe_antisymm {a b : ℕ} (hab : TreeLe a b) (hba : TreeLe b a) : a = b :=
  le_antisymm (treeLe_imp_le hab) (treeLe_imp_le hba)

private def treeChild (s : ℕ) (b : Bool) : ℕ :=
  cond b (2 * s + 2) (2 * s + 1)

private lemma treeLt_child (s : ℕ) (b : Bool) : TreeLt s (treeChild s b) := by
  cases b
  · exact ⟨1, by omega, 0, by omega, by simp [treeChild]; omega⟩
  · exact ⟨1, by omega, 1, by omega, by simp [treeChild]; omega⟩

private lemma treeChild_disjoint (s : ℕ) {t : ℕ}
    (h₀ : TreeLe (treeChild s false) t) (h₁ : TreeLe (treeChild s true) t) : False := by
  rw [treeLe_iff] at h₀ h₁
  obtain ⟨a, r₀, hr₀, he₀⟩ := h₀
  obtain ⟨b, r₁, hr₁, he₁⟩ := h₁
  simp only [treeChild, Bool.cond_false, Bool.cond_true] at he₀ he₁
  rcases lt_trichotomy a b with hab | rfl | hba
  · obtain ⟨c, hc, rfl⟩ : ∃ c, 0 < c ∧ b = a + c := ⟨b - a, by omega, by omega⟩
    have h2c : 2 ≤ 2 ^ c := by
      calc 2 = 2 ^ 1 := (pow_one 2).symm
        _ ≤ 2 ^ c := Nat.pow_le_pow_right (by omega) hc
    have hbig : (2 * s + 3) * 2 ^ (a + c) ≥ (4 * s + 6) * 2 ^ a := by
      rw [pow_add]
      calc (2 * s + 3) * (2 ^ a * 2 ^ c) = (2 * s + 3) * 2 ^ c * 2 ^ a := by
            rw [← mul_assoc, mul_assoc (2 * s + 3), mul_comm (2 ^ a), ← mul_assoc]
        _ ≥ (2 * s + 3) * 2 * 2 ^ a :=
          Nat.mul_le_mul_right _ (Nat.mul_le_mul_left _ h2c)
        _ = (4 * s + 6) * 2 ^ a := congrArg (· * 2 ^ a) (by omega)
    have hsmall : (2 * s + 2) * 2 ^ a + r₀ < (2 * s + 3) * 2 ^ a := by
      calc (2 * s + 2) * 2 ^ a + r₀ < (2 * s + 2) * 2 ^ a + 2 ^ a := by omega
        _ = (2 * s + 3) * 2 ^ a := (add_one_mul (2 * s + 2) (2 ^ a)).symm
    have hcmp : (2 * s + 3) * 2 ^ a ≤ (4 * s + 6) * 2 ^ a :=
      Nat.mul_le_mul_right _ (by omega)
    exact absurd (he₀.symm.trans he₁) (Nat.ne_of_lt (lt_of_lt_of_le hsmall (le_trans hcmp
      (le_trans hbig (Nat.le_add_right _ _)))))
  · have hsmall : (2 * s + 2) * 2 ^ a + r₀ < (2 * s + 3) * 2 ^ a := by
      calc (2 * s + 2) * 2 ^ a + r₀ < (2 * s + 2) * 2 ^ a + 2 ^ a := by omega
        _ = (2 * s + 3) * 2 ^ a := (add_one_mul (2 * s + 2) (2 ^ a)).symm
    exact absurd (he₀.symm.trans he₁)
      (Nat.ne_of_lt (lt_of_lt_of_le hsmall (Nat.le_add_right _ _)))
  · obtain ⟨c, hc, rfl⟩ : ∃ c, 0 < c ∧ a = b + c := ⟨a - b, by omega, by omega⟩
    have h2c : 2 ≤ 2 ^ c := by
      calc 2 = 2 ^ 1 := (pow_one 2).symm
        _ ≤ 2 ^ c := Nat.pow_le_pow_right (by omega) hc
    have hbig : (2 * s + 2) * 2 ^ (b + c) ≥ (4 * s + 4) * 2 ^ b := by
      rw [pow_add]
      calc (2 * s + 2) * (2 ^ b * 2 ^ c) = (2 * s + 2) * 2 ^ c * 2 ^ b := by
            rw [← mul_assoc, mul_assoc (2 * s + 2), mul_comm (2 ^ b), ← mul_assoc]
        _ ≥ (2 * s + 2) * 2 * 2 ^ b :=
          Nat.mul_le_mul_right _ (Nat.mul_le_mul_left _ h2c)
        _ = (4 * s + 4) * 2 ^ b := congrArg (· * 2 ^ b) (by omega)
    have hsmall : (2 * s + 3) * 2 ^ b + r₁ < (2 * s + 4) * 2 ^ b := by
      calc (2 * s + 3) * 2 ^ b + r₁ < (2 * s + 3) * 2 ^ b + 2 ^ b := by omega
        _ = (2 * s + 4) * 2 ^ b := (add_one_mul (2 * s + 3) (2 ^ b)).symm
    have hcmp : (2 * s + 4) * 2 ^ b ≤ (4 * s + 4) * 2 ^ b :=
      Nat.mul_le_mul_right _ (by omega)
    exact absurd (he₁.symm.trans he₀) (Nat.ne_of_lt (lt_of_lt_of_le hsmall (le_trans hcmp
      (le_trans hbig (Nat.le_add_right _ _)))))

private def treeWalk : ℕ → List Bool → ℕ
  | s, [] => s
  | s, b :: w => treeWalk (treeChild s b) w

private lemma treeLe_treeWalk : ∀ (s : ℕ) (w : List Bool), TreeLe s (treeWalk s w)
  | s, [] => treeLe_refl s
  | s, b :: w =>
    Or.inr (treeLt_treeLe_trans (treeLt_child s b) (treeLe_treeWalk (treeChild s b) w))

private lemma treeWalk_append : ∀ (s : ℕ) (w₁ w₂ : List Bool),
    treeWalk s (w₁ ++ w₂) = treeWalk (treeWalk s w₁) w₂
  | _, [], _ => rfl
  | s, b :: w₁, w₂ => treeWalk_append (treeChild s b) w₁ w₂

private lemma treeLe_treeWalk_of_prefix {w₁ w₂ : List Bool} (h : w₁ <+: w₂) (s : ℕ) :
    TreeLe (treeWalk s w₁) (treeWalk s w₂) := by
  obtain ⟨v, rfl⟩ := h
  rw [treeWalk_append]
  exact treeLe_treeWalk _ v

private lemma treeWalk_incomparable :
    ∀ (s : ℕ) (w₁ w₂ : List Bool), w₁.length ≤ w₂.length → ¬ (w₁ <+: w₂) →
      ∀ t : ℕ, TreeLe (treeWalk s w₁) t → TreeLe (treeWalk s w₂) t → False
  | _, [], _, _, hnot, _, _, _ => hnot List.nil_prefix
  | _, _ :: _, [], hlen, _, _, _, _ => absurd hlen (by simp)
  | s, b₁ :: w₁, b₂ :: w₂, hlen, hnot, t, ht₁, ht₂ => by
    by_cases hb : b₁ = b₂
    · subst hb
      refine treeWalk_incomparable (treeChild s b₁) w₁ w₂ (by simpa using hlen)
        (fun hp => hnot (List.cons_prefix_cons.mpr ⟨rfl, hp⟩)) t ht₁ ht₂
    · have h₁' : TreeLe (treeChild s b₁) t :=
        treeLe_trans (treeLe_treeWalk (treeChild s b₁) w₁) ht₁
      have h₂' : TreeLe (treeChild s b₂) t :=
        treeLe_trans (treeLe_treeWalk (treeChild s b₂) w₂) ht₂
      cases b₁ <;> cases b₂
      · exact hb rfl
      · exact treeChild_disjoint s h₁' h₂'
      · exact treeChild_disjoint s h₂' h₁'
      · exact hb rfl

private lemma treeWalk_ge_length : ∀ (s : ℕ) (w : List Bool), s + w.length ≤ treeWalk s w
  | s, [] => by simp [treeWalk]
  | s, b :: w => by
    have ih := treeWalk_ge_length (treeChild s b) w
    have hc : s + 1 ≤ treeChild s b := by cases b <;> simp [treeChild] <;> omega
    simp only [treeWalk, List.length_cons]
    omega

end BinaryTree

/-! ### Section 5: Cone-dense complete 1-type with Skolem-function canonization -/

section ConeDenseType

/-- The total function `ℕ → ℕ` defined by `α : Formula 2` via least witness (defaulting to `0`). -/
private noncomputable def fnOf (α : Formula 2) (t : ℕ) : ℕ :=
  letI := Classical.decPred (fun y : ℕ => α.Realize natArith ![t, y])
  letI := Classical.dec (∃ y : ℕ, α.Realize natArith ![t, y])
  if h : ∃ y : ℕ, α.Realize natArith ![t, y] then Nat.find h else 0

private lemma fFnGraph_fnOf (α : Formula 2) (t y : ℕ) :
    (fFnGraph α).Realize natArith ![t, y] ↔ y = fnOf α t := by
  let _ := Classical.decPred (fun z : ℕ => α.Realize natArith ![t, z])
  let _ := Classical.dec (∃ z : ℕ, α.Realize natArith ![t, z])
  rw [← snoc_one_eq, fFnGraph_realize]
  simp only [snoc_one_eq, fnOf]
  by_cases hex : ∃ z : ℕ, α.Realize natArith ![t, z]
  · simp only [dif_pos hex]
    constructor
    · rintro (⟨hy, hmin⟩ | ⟨hne, -⟩)
      · exact le_antisymm (le_of_not_gt fun hlt => hmin _ hlt (Nat.find_spec hex))
          (Nat.find_min' hex hy)
      · exact absurd hex hne
    · rintro rfl
      exact Or.inl ⟨Nat.find_spec hex, fun z hz => Nat.find_min hex hz⟩
  · simp only [dif_neg hex]
    constructor
    · rintro (⟨hy, -⟩ | ⟨-, rfl⟩)
      · exact absurd ⟨y, hy⟩ hex
      · rfl
    · rintro rfl
      exact Or.inr ⟨hex, rfl⟩

private def sat1 (ψ : Formula 1) (t : ℕ) : Prop := ψ.Realize natArith ![t]

/-- `ConeDense s ψ` means `ψ` holds cofinally above `s` in `(ℕ, ≺)` and implies `s ≺ t`. -/
private def ConeDense (s : ℕ) (ψ : Formula 1) : Prop :=
  (∀ t : ℕ, sat1 ψ t → TreeLt s t) ∧
  (∀ u : ℕ, TreeLe s u → ∃ t : ℕ, TreeLt u t ∧ sat1 ψ t)

private lemma coneDense_nonempty {s : ℕ} {ψ : Formula 1} (h : ConeDense s ψ) :
    ∃ t : ℕ, sat1 ψ t := by
  obtain ⟨t, -, ht⟩ := h.2 s (treeLe_refl s)
  exact ⟨t, ht⟩

private def NatCofinal (E : Set ℕ) : Prop :=
  ∀ N : ℕ, ∃ x ∈ E, N < x

private lemma coneDense_infinite_above {s : ℕ} {ψ : Formula 1} (h : ConeDense s ψ)
    {u : ℕ} (hu : TreeLe s u) : NatCofinal {t : ℕ | sat1 ψ t ∧ TreeLt u t} := fun k => by
  let v := treeWalk u (List.replicate (k + 1) false)
  have huv : TreeLe u v := treeLe_treeWalk u _
  have hsv : TreeLe s v := treeLe_trans hu huv
  obtain ⟨t, hvt, ht⟩ := h.2 v hsv
  refine ⟨t, ⟨ht, treeLe_treeLt_trans huv hvt⟩, ?_⟩
  have h1 : u + (k + 1) ≤ v := by simpa using treeWalk_ge_length u (List.replicate (k + 1) false)
  have h2 : v < t := treeLt_imp_lt hvt
  omega

/-- Formula asserting `s ≺ t` for a fixed numeral `s : ℕ`. -/
private def fAbove (s : ℕ) : Formula 1 :=
  treeLtF.subst ![tNat s, .var 0]

private lemma sat1_fAbove (s t : ℕ) : sat1 (fAbove s) t ↔ TreeLt s t := by
  simp only [sat1, fAbove, formula_subst_realize]
  have h : (fun i : Fin 2 => (![tNat s, Term.var 0] i).eval natArith ![t]) = ![s, t] := by
    funext i
    refine Fin.cases (by simp [tNat_eval]) (fun j => ?_) i
    exact Fin.cases rfl (fun k => k.elim0) j
  rw [h, treeLtF_realize_nat]

private def State := ℕ × Formula 1

private def StateInv (st : State) : Prop := ConeDense st.1 st.2

private def initState : State := (0, fAbove 0)

private lemma initState_inv : StateInv initState := by
  refine ⟨fun t ht => (sat1_fAbove 0 t).mp ht, fun u hu => ?_⟩
  refine ⟨treeChild u false, treeLt_child u false, (sat1_fAbove 0 _).mpr ?_⟩
  exact treeLe_treeLt_trans hu (treeLt_child u false)

/-- Single completeness step: refine `(s, ψ)` to `(s', ψ')` with `s ≺ s'`, `ψ' → ψ`, and `ψ'`
deciding `φ : Formula 1`. -/
private lemma exists_decide_step (st : State) (hst : StateInv st) (φ : Formula 1) :
    ∃ st' : State, StateInv st' ∧ TreeLt st.1 st'.1 ∧
      (∀ t, sat1 st'.2 t → sat1 st.2 t) ∧
      ((∀ t, sat1 st'.2 t → sat1 φ t) ∨ (∀ t, sat1 st'.2 t → ¬ sat1 φ t)) := by
  by_cases hdense : ∃ s' : ℕ, TreeLt st.1 s' ∧
      ∀ u : ℕ, TreeLe s' u → ∃ t : ℕ, TreeLt u t ∧ sat1 st.2 t ∧ sat1 φ t
  · obtain ⟨s', hs', hd⟩ := hdense
    let ψ' : Formula 1 := fAnd (fAbove s') (fAnd st.2 φ)
    refine ⟨(s', ψ'), ⟨?_, ?_⟩, hs', ?_, Or.inl ?_⟩
    · intro t ht
      simp only [sat1, ψ', fAnd_realize] at ht
      exact (sat1_fAbove s' t).mp ht.1
    · intro u hu
      obtain ⟨t, hut, h1, h2⟩ := hd u hu
      refine ⟨t, hut, ?_⟩
      simp only [sat1, ψ', fAnd_realize]
      exact ⟨(sat1_fAbove s' t).mpr (treeLe_treeLt_trans hu hut), h1, h2⟩
    · intro t ht
      simp only [sat1, ψ', fAnd_realize] at ht
      exact ht.2.1
    · intro t ht
      simp only [sat1, ψ', fAnd_realize] at ht
      exact ht.2.2
  · push Not at hdense
    obtain ⟨u₀, hu₀, hkill⟩ := hdense (treeChild st.1 false) (treeLt_child st.1 false)
    have hsu₀ : TreeLt st.1 u₀ := treeLt_treeLe_trans (treeLt_child st.1 false) hu₀
    let ψ' : Formula 1 := fAnd (fAbove u₀) (fAnd st.2 (fNot φ))
    refine ⟨(u₀, ψ'), ⟨?_, ?_⟩, hsu₀, ?_, Or.inr ?_⟩
    · intro t ht
      simp only [sat1, ψ', fAnd_realize] at ht
      exact (sat1_fAbove u₀ t).mp ht.1
    · intro v hv
      obtain ⟨t, hvt, ht⟩ := hst.2 v (Or.inr (treeLt_treeLe_trans hsu₀ hv))
      have hnotφ : ¬ sat1 φ t := hkill t (treeLe_treeLt_trans hv hvt) ht
      refine ⟨t, hvt, ?_⟩
      simp only [sat1, ψ', fAnd_realize, fNot_realize]
      exact ⟨(sat1_fAbove u₀ t).mpr (treeLe_treeLt_trans hv hvt), ht, hnotφ⟩
    · intro t ht
      simp only [sat1, ψ', fAnd_realize] at ht
      exact ht.2.1
    · intro t ht
      simp only [sat1, ψ', fAnd_realize, fNot_realize] at ht
      exact ht.2.2

private noncomputable def decideStep (st : State) (φ : Formula 1) : State :=
  letI := Classical.dec (StateInv st)
  if h : StateInv st then Classical.choose (exists_decide_step st h φ) else st

private def listMax : List ℕ → ℕ
  | [] => 0
  | x :: xs => max x (listMax xs)

private lemma le_listMax {x : ℕ} : ∀ {xs : List ℕ}, x ∈ xs → x ≤ listMax xs
  | _ :: _, .head _ => le_max_left _ _
  | _ :: _, .tail _ h => le_trans (le_listMax h) (le_max_right _ _)

/-- Single Skolem-canonization step: refine `(s, ψ)` to `(s', ψ')` with `s ≺ s'` and `ψ' → ψ` so
that `fnOf α` is either constant on `ψ'` or satisfies `r ≤ fnOf α t` for all `t > H r` in `ψ'`. -/
private lemma exists_canon_step (st : State) (hst : StateInv st) (α : Formula 2) :
    ∃ st' : State, StateInv st' ∧ TreeLt st.1 st'.1 ∧
      (∀ t, sat1 st'.2 t → sat1 st.2 t) ∧
      ((∃ n : ℕ, ∀ t, sat1 st'.2 t → fnOf α t = n) ∨
        (∃ H : ℕ → ℕ, ∀ r t : ℕ, sat1 st'.2 t → H r < t → r ≤ fnOf α t)) := by
  by_cases hconst : ∃ (n s' : ℕ), TreeLt st.1 s' ∧
      ∀ u : ℕ, TreeLe s' u → ∃ t : ℕ, TreeLt u t ∧ sat1 st.2 t ∧ fnOf α t = n
  · obtain ⟨n, s', hs', hd⟩ := hconst
    let eqN : Formula 1 := (fFnGraph α).subst ![.var 0, tNat n]
    have heqN : ∀ t : ℕ, sat1 eqN t ↔ fnOf α t = n := by
      intro t
      simp only [sat1, eqN, formula_subst_realize]
      have h : (fun i : Fin 2 => (![Term.var 0, tNat n] i).eval natArith ![t]) = ![t, n] := by
        funext i
        refine Fin.cases rfl (fun j => ?_) i
        exact Fin.cases (by simp [tNat_eval]) (fun k => k.elim0) j
      rw [h, fFnGraph_fnOf, eq_comm]
    let ψ' : Formula 1 := fAnd (fAbove s') (fAnd st.2 eqN)
    refine ⟨(s', ψ'), ⟨?_, ?_⟩, hs', ?_, Or.inl ⟨n, ?_⟩⟩
    · intro t ht
      simp only [sat1, ψ', fAnd_realize] at ht
      exact (sat1_fAbove s' t).mp ht.1
    · intro u hu
      obtain ⟨t, hut, h1, h2⟩ := hd u hu
      refine ⟨t, hut, ?_⟩
      simp only [sat1, ψ', fAnd_realize]
      exact ⟨(sat1_fAbove s' t).mpr (treeLe_treeLt_trans hu hut), h1, (heqN t).mpr h2⟩
    · intro t ht
      simp only [sat1, ψ', fAnd_realize] at ht
      exact ht.2.1
    · intro t ht
      simp only [sat1, ψ', fAnd_realize] at ht
      exact (heqN t).mp ht.2.2
  · push Not at hconst
    have havoid : ∀ (r u : ℕ), TreeLt st.1 u →
        ∃ w : ℕ, TreeLe u w ∧ ∀ t : ℕ, TreeLt w t → sat1 st.2 t → r ≤ fnOf α t := by
      intro r
      induction r with
      | zero => exact fun u _ => ⟨u, treeLe_refl u, fun _ _ _ => Nat.zero_le _⟩
      | succ r ih =>
        intro u hu
        obtain ⟨w₀, huw₀, hw₀⟩ := ih u hu
        have hsw₀ : TreeLt st.1 w₀ := treeLt_treeLe_trans hu huw₀
        obtain ⟨w₁, hw₀w₁, hw₁⟩ := hconst r w₀ hsw₀
        refine ⟨w₁, treeLe_trans huw₀ hw₀w₁, fun t htw₁ ht => ?_⟩
        have hge : r ≤ fnOf α t := hw₀ t (treeLe_treeLt_trans hw₀w₁ htw₁) ht
        have hne : fnOf α t ≠ r := hw₁ t htw₁ ht
        omega
    -- Express `GoodW(u, w) := u ≼ w ∧ ∀ t, w ≺ t → ψ(t) → u ≤ fnOf α t` as a `Formula 2`.
    let goodW : Formula 2 :=
      fAnd treeLeF
        (.all (.imp (treeLtF.rename ![1, 2])
          (.imp (st.2.rename ![2])
            (fEx (fAnd ((fFnGraph α).rename ![2, 3]) (fLe (.var 0) (.var 3)))))))
    have hgoodW : ∀ u w : ℕ, goodW.Realize natArith ![u, w] ↔
        TreeLe u w ∧ ∀ t : ℕ, TreeLt w t → sat1 st.2 t → u ≤ fnOf α t := by
      intro u w
      simp only [goodW, fAnd_realize, Formula.Realize, fEx_realize,
        formula_rename_realize, fLe_realize, Term.eval]
      refine and_congr (treeLeF_realize_nat u w) (forall_congr' fun t => ?_)
      have h1 : treeLtF.Realize natArith (Fin.snoc ![u, w] t ∘ (![1, 2] : Fin 2 → Fin 3)) ↔
          TreeLt w t := by
        rw [← treeLtF_realize_nat w t]
        exact iff_of_eq (congrArg (treeLtF.Realize natArith)
          (funext fun i => Fin.cases rfl (fun j => Fin.cases rfl (fun k => k.elim0) j) i))
      have h2 : st.2.Realize natArith (Fin.snoc ![u, w] t ∘ (![2] : Fin 1 → Fin 3)) ↔
          sat1 st.2 t :=
        iff_of_eq (congrArg (st.2.Realize natArith)
          (funext fun i => Fin.cases rfl (fun j => j.elim0) i))
      have h3 : ∀ y : ℕ, (fFnGraph α).Realize natArith
          (Fin.snoc (Fin.snoc ![u, w] t) y ∘ (![2, 3] : Fin 2 → Fin 4)) ↔ y = fnOf α t := by
        intro y
        rw [← fFnGraph_fnOf α t y]
        exact iff_of_eq (congrArg ((fFnGraph α).Realize natArith)
          (funext fun i => Fin.cases rfl (fun j => Fin.cases rfl (fun k => k.elim0) j) i))
      refine imp_congr h1 (imp_congr h2 ?_)
      simp only [h3]
      exact ⟨fun ⟨_, hy, hle⟩ => hy ▸ hle, fun hle => ⟨fnOf α t, rfl, hle⟩⟩
    -- Express `GoodT(w, t) := w ≺ t ∧ ψ(t)` as a `Formula 2`.
    let goodT : Formula 2 := fAnd treeLtF (st.2.rename ![1])
    have hgoodT : ∀ w t : ℕ, goodT.Realize natArith ![w, t] ↔ TreeLt w t ∧ sat1 st.2 t := by
      intro w t
      simp only [goodT, fAnd_realize, formula_rename_realize]
      refine and_congr (treeLtF_realize_nat w t) ?_
      exact iff_of_eq (congrArg (st.2.Realize natArith)
        (funext fun i => Fin.cases rfl (fun j => j.elim0) i))
    let s' : ℕ := treeChild st.1 false
    have hs' : TreeLt st.1 s' := treeLt_child st.1 false
    have hwStar : ∀ u : ℕ, TreeLe s' u →
        TreeLe u (fnOf goodW u) ∧
        ∀ t : ℕ, TreeLt (fnOf goodW u) t → sat1 st.2 t → u ≤ fnOf α t := by
      intro u hu
      have hex : ∃ w : ℕ, goodW.Realize natArith ![u, w] := by
        obtain ⟨w, hw⟩ := havoid u u (treeLt_treeLe_trans hs' hu)
        exact ⟨w, (hgoodW u w).mpr hw⟩
      have hspec : (fFnGraph goodW).Realize natArith ![u, fnOf goodW u] :=
        (fFnGraph_fnOf goodW u _).mpr rfl
      rw [← snoc_one_eq, fFnGraph_realize] at hspec
      simp only [snoc_one_eq] at hspec
      rcases hspec with ⟨hg, -⟩ | ⟨hne, -⟩
      · exact (hgoodW u _).mp hg
      · exact absurd hex hne
    have htStar : ∀ u : ℕ, TreeLe s' u →
        TreeLt (fnOf goodW u) (fnOf goodT (fnOf goodW u)) ∧
        sat1 st.2 (fnOf goodT (fnOf goodW u)) := by
      intro u hu
      have hsw : TreeLe st.1 (fnOf goodW u) :=
        Or.inr (treeLt_treeLe_trans hs' (treeLe_trans hu (hwStar u hu).1))
      have hex : ∃ t : ℕ, goodT.Realize natArith ![fnOf goodW u, t] := by
        obtain ⟨t, ht⟩ := hst.2 (fnOf goodW u) hsw
        exact ⟨t, (hgoodT _ t).mpr ht⟩
      have hspec : (fFnGraph goodT).Realize natArith ![fnOf goodW u, fnOf goodT (fnOf goodW u)] :=
        (fFnGraph_fnOf goodT _ _).mpr rfl
      rw [← snoc_one_eq, fFnGraph_realize] at hspec
      simp only [snoc_one_eq] at hspec
      rcases hspec with ⟨hg, -⟩ | ⟨hne, -⟩
      · exact (hgoodT _ _).mp hg
      · exact absurd hex hne
    -- Define `ψ'(t) := ∃ u, s' ≼ u ∧ ∃ w, w = fnOf goodW u ∧ t = fnOf goodT w`.
    let ψ' : Formula 1 :=
      fEx (fAnd (treeLeF.subst ![tNat s', .var 1])
        (fEx (fAnd ((fFnGraph goodW).rename ![1, 2]) ((fFnGraph goodT).rename ![2, 0]))))
    have hψ' : ∀ t : ℕ, sat1 ψ' t ↔
        ∃ u : ℕ, TreeLe s' u ∧ t = fnOf goodT (fnOf goodW u) := by
      intro t
      simp only [sat1, ψ', fEx_realize, fAnd_realize, formula_subst_realize,
        formula_rename_realize]
      refine exists_congr fun u => and_congr ?_ ?_
      · rw [← treeLeF_realize_nat s' u]
        exact iff_of_eq (congrArg (treeLeF.Realize natArith)
          (funext fun i => Fin.cases (tNat_eval natArith _ s')
            (fun j => Fin.cases rfl (fun k => k.elim0) j) i))
      · have hstep : ∀ w : ℕ,
            (fFnGraph goodW).Realize natArith
              (Fin.snoc (Fin.snoc ![t] u) w ∘ (![1, 2] : Fin 2 → Fin 3)) ∧
            (fFnGraph goodT).Realize natArith
              (Fin.snoc (Fin.snoc ![t] u) w ∘ (![2, 0] : Fin 2 → Fin 3)) ↔
            w = fnOf goodW u ∧ t = fnOf goodT w := fun w => by
          refine and_congr ?_ ?_
          · rw [← fFnGraph_fnOf goodW u w]
            exact iff_of_eq (congrArg ((fFnGraph goodW).Realize natArith)
              (funext fun i => Fin.cases rfl (fun j => Fin.cases rfl (fun k => k.elim0) j) i))
          · rw [← fFnGraph_fnOf goodT w t]
            exact iff_of_eq (congrArg ((fFnGraph goodT).Realize natArith)
              (funext fun i => Fin.cases rfl (fun j => Fin.cases rfl (fun k => k.elim0) j) i))
        simp only [hstep]
        exact ⟨fun ⟨_, hw, ht⟩ => hw ▸ ht, fun ht => ⟨fnOf goodW u, rfl, ht⟩⟩
    let H : ℕ → ℕ := fun r => listMax ((List.range r).map fun u => fnOf goodT (fnOf goodW u))
    refine ⟨(s', ψ'), ⟨?_, ?_⟩, hs', ?_, Or.inr ⟨H, ?_⟩⟩
    · intro t ht
      obtain ⟨u, hu, rfl⟩ := (hψ' t).mp ht
      exact treeLe_treeLt_trans (treeLe_trans hu (hwStar u hu).1) (htStar u hu).1
    · intro u hu
      refine ⟨fnOf goodT (fnOf goodW u),
        treeLe_treeLt_trans (hwStar u hu).1 (htStar u hu).1, (hψ' _).mpr ⟨u, hu, rfl⟩⟩
    · intro t ht
      obtain ⟨u, hu, rfl⟩ := (hψ' t).mp ht
      exact (htStar u hu).2
    · intro r t ht hHt
      obtain ⟨u, hu, rfl⟩ := (hψ' t).mp ht
      have hur : r ≤ u := by
        by_contra hlt
        have hmem : fnOf goodT (fnOf goodW u) ∈
            (List.range r).map fun v => fnOf goodT (fnOf goodW v) :=
          List.mem_map.mpr ⟨u, List.mem_range.mpr (by omega), rfl⟩
        exact absurd (le_listMax hmem) (not_le_of_gt hHt)
      exact le_trans hur ((hwStar u hu).2 _ (htStar u hu).1 (htStar u hu).2)

private noncomputable def canonStep (st : State) (α : Formula 2) : State :=
  letI := Classical.dec (StateInv st)
  if h : StateInv st then Classical.choose (exists_canon_step st h α) else st

private lemma decideStep_spec {st : State} (h : StateInv st) (φ : Formula 1) :
    StateInv (decideStep st φ) ∧ TreeLt st.1 (decideStep st φ).1 ∧
      (∀ t, sat1 (decideStep st φ).2 t → sat1 st.2 t) ∧
      ((∀ t, sat1 (decideStep st φ).2 t → sat1 φ t) ∨
        (∀ t, sat1 (decideStep st φ).2 t → ¬ sat1 φ t)) := by
  let _ := Classical.dec (StateInv st)
  have heq : decideStep st φ = Classical.choose (exists_decide_step st h φ) := dif_pos h
  rw [heq]
  exact Classical.choose_spec (exists_decide_step st h φ)

private lemma canonStep_spec {st : State} (h : StateInv st) (α : Formula 2) :
    StateInv (canonStep st α) ∧ TreeLt st.1 (canonStep st α).1 ∧
      (∀ t, sat1 (canonStep st α).2 t → sat1 st.2 t) ∧
      ((∃ n : ℕ, ∀ t, sat1 (canonStep st α).2 t → fnOf α t = n) ∨
        (∃ H : ℕ → ℕ, ∀ r t : ℕ, sat1 (canonStep st α).2 t → H r < t → r ≤ fnOf α t)) := by
  let _ := Classical.dec (StateInv st)
  have heq : canonStep st α = Classical.choose (exists_canon_step st h α) := dif_pos h
  rw [heq]
  exact Classical.choose_spec (exists_canon_step st h α)

/-- Exhaustive depth-indexed enumeration of `Term n` and `Formula n`. -/
private def allTerms (n : ℕ) : ℕ → List (Term n)
  | 0 => .zero :: .one :: (List.finRange n).map .var
  | d + 1 =>
    let ts := allTerms n d
    ts ++ ts.flatMap (fun s => ts.map (.add s)) ++ ts.flatMap (fun s => ts.map (.mul s))

private lemma allTerms_mono {n : ℕ} : ∀ {d₁ d₂ : ℕ}, d₁ ≤ d₂ →
    ∀ {t : Term n}, t ∈ allTerms n d₁ → t ∈ allTerms n d₂ := by
  intro d₁ d₂ hle
  induction hle with
  | refl => exact fun h => h
  | step _ ih =>
    intro t ht
    exact List.mem_append_left _ (List.mem_append_left _ (ih ht))

private lemma exists_mem_allTerms {n : ℕ} : ∀ t : Term n, ∃ d : ℕ, t ∈ allTerms n d
  | .zero => ⟨0, by simp [allTerms]⟩
  | .one => ⟨0, by simp [allTerms]⟩
  | .var i => ⟨0, by simp [allTerms]⟩
  | .add s t => by
    obtain ⟨d₁, h₁⟩ := exists_mem_allTerms s
    obtain ⟨d₂, h₂⟩ := exists_mem_allTerms t
    let d := max d₁ d₂
    have hs : s ∈ allTerms n d := allTerms_mono (le_max_left _ _) h₁
    have ht : t ∈ allTerms n d := allTerms_mono (le_max_right _ _) h₂
    refine ⟨d + 1, List.mem_append_left _ (List.mem_append_right _ ?_)⟩
    exact List.mem_flatMap.mpr ⟨s, hs, List.mem_map.mpr ⟨t, ht, rfl⟩⟩
  | .mul s t => by
    obtain ⟨d₁, h₁⟩ := exists_mem_allTerms s
    obtain ⟨d₂, h₂⟩ := exists_mem_allTerms t
    let d := max d₁ d₂
    have hs : s ∈ allTerms n d := allTerms_mono (le_max_left _ _) h₁
    have ht : t ∈ allTerms n d := allTerms_mono (le_max_right _ _) h₂
    refine ⟨d + 1, List.mem_append_right _ ?_⟩
    exact List.mem_flatMap.mpr ⟨s, hs, List.mem_map.mpr ⟨t, ht, rfl⟩⟩

private def allFormulas : ℕ → (n : ℕ) → List (Formula n)
  | 0, _ => [.falsum]
  | d + 1, n =>
    let ts := allTerms n d
    let fs := allFormulas d n
    fs ++ ts.flatMap (fun s => ts.map (.equal s)) ++
      ts.flatMap (fun s => ts.map (.less s)) ++
      fs.flatMap (fun φ => fs.map (.imp φ)) ++
      (allFormulas d (n + 1)).map .all

private lemma allFormulas_mono : ∀ {d₁ d₂ : ℕ}, d₁ ≤ d₂ →
    ∀ {n : ℕ} {φ : Formula n}, φ ∈ allFormulas d₁ n → φ ∈ allFormulas d₂ n := by
  intro d₁ d₂ hle
  induction hle with
  | refl => exact fun h => h
  | step _ ih =>
    intro n φ hφ
    exact List.mem_append_left _ (List.mem_append_left _
      (List.mem_append_left _ (List.mem_append_left _ (ih hφ))))

private lemma exists_mem_allFormulas : ∀ {n : ℕ} (φ : Formula n), ∃ d : ℕ, φ ∈ allFormulas d n
  | _, .falsum => ⟨0, by simp [allFormulas]⟩
  | _, .equal s t => by
    obtain ⟨d₁, h₁⟩ := exists_mem_allTerms s
    obtain ⟨d₂, h₂⟩ := exists_mem_allTerms t
    let d := max d₁ d₂
    have hs := allTerms_mono (le_max_left d₁ d₂) h₁
    have ht := allTerms_mono (le_max_right d₁ d₂) h₂
    refine ⟨d + 1, List.mem_append_left _ (List.mem_append_left _
      (List.mem_append_left _ (List.mem_append_right _ ?_)))⟩
    exact List.mem_flatMap.mpr ⟨s, hs, List.mem_map.mpr ⟨t, ht, rfl⟩⟩
  | _, .less s t => by
    obtain ⟨d₁, h₁⟩ := exists_mem_allTerms s
    obtain ⟨d₂, h₂⟩ := exists_mem_allTerms t
    let d := max d₁ d₂
    have hs := allTerms_mono (le_max_left d₁ d₂) h₁
    have ht := allTerms_mono (le_max_right d₁ d₂) h₂
    refine ⟨d + 1, List.mem_append_left _ (List.mem_append_left _
      (List.mem_append_right _ ?_))⟩
    exact List.mem_flatMap.mpr ⟨s, hs, List.mem_map.mpr ⟨t, ht, rfl⟩⟩
  | _, .imp φ ψ => by
    obtain ⟨d₁, h₁⟩ := exists_mem_allFormulas φ
    obtain ⟨d₂, h₂⟩ := exists_mem_allFormulas ψ
    let d := max d₁ d₂
    have hφ := allFormulas_mono (le_max_left d₁ d₂) h₁
    have hψ := allFormulas_mono (le_max_right d₁ d₂) h₂
    refine ⟨d + 1, List.mem_append_left _ (List.mem_append_right _ ?_)⟩
    exact List.mem_flatMap.mpr ⟨φ, hφ, List.mem_map.mpr ⟨ψ, hψ, rfl⟩⟩
  | _, .all φ => by
    obtain ⟨d, hd⟩ := exists_mem_allFormulas φ
    exact ⟨d + 1, List.mem_append_right _ (List.mem_map.mpr ⟨φ, hd, rfl⟩)⟩

private noncomputable def foldDecide : State → List (Formula 1) → State
  | st, [] => st
  | st, φ :: φs => foldDecide (decideStep st φ) φs

private noncomputable def foldCanon : State → List (Formula 2) → State
  | st, [] => st
  | st, α :: αs => foldCanon (canonStep st α) αs

private lemma foldDecide_inv : ∀ (φs : List (Formula 1)) {st : State}, StateInv st →
    StateInv (foldDecide st φs) ∧ TreeLe st.1 (foldDecide st φs).1 ∧
      (∀ t, sat1 (foldDecide st φs).2 t → sat1 st.2 t) ∧
      ∀ φ ∈ φs, (∀ t, sat1 (foldDecide st φs).2 t → sat1 φ t) ∨
        (∀ t, sat1 (foldDecide st φs).2 t → ¬ sat1 φ t)
  | [], _, hst => ⟨hst, treeLe_refl _, fun _ h => h, fun _ h => absurd h List.not_mem_nil⟩
  | φ :: φs, st, hst => by
    obtain ⟨h1, hlt, himp, hdec⟩ := decideStep_spec hst φ
    obtain ⟨h2, hle, himp2, hall⟩ := foldDecide_inv φs h1
    refine ⟨h2, Or.inr (treeLt_treeLe_trans hlt hle), fun t ht => himp t (himp2 t ht), ?_⟩
    intro ψ hψ
    rcases List.mem_cons.mp hψ with rfl | hmem
    · exact hdec.imp (fun h t ht => h t (himp2 t ht)) (fun h t ht => h t (himp2 t ht))
    · exact hall ψ hmem

private lemma foldCanon_inv : ∀ (αs : List (Formula 2)) {st : State}, StateInv st →
    StateInv (foldCanon st αs) ∧ TreeLe st.1 (foldCanon st αs).1 ∧
      (∀ t, sat1 (foldCanon st αs).2 t → sat1 st.2 t) ∧
      ∀ α ∈ αs, (∃ n : ℕ, ∀ t, sat1 (foldCanon st αs).2 t → fnOf α t = n) ∨
        (∃ H : ℕ → ℕ, ∀ r t : ℕ, sat1 (foldCanon st αs).2 t → H r < t → r ≤ fnOf α t)
  | [], _, hst => ⟨hst, treeLe_refl _, fun _ h => h, fun _ h => absurd h List.not_mem_nil⟩
  | α :: αs, st, hst => by
    obtain ⟨h1, hlt, himp, hcan⟩ := canonStep_spec hst α
    obtain ⟨h2, hle, himp2, hall⟩ := foldCanon_inv αs h1
    refine ⟨h2, Or.inr (treeLt_treeLe_trans hlt hle), fun t ht => himp t (himp2 t ht), ?_⟩
    intro β hβ
    rcases List.mem_cons.mp hβ with rfl | hmem
    · refine hcan.imp (fun ⟨n, hn⟩ => ⟨n, fun t ht => hn t (himp2 t ht)⟩)
        (fun ⟨H, hH⟩ => ⟨H, fun r t ht hr => hH r t (himp2 t ht) hr⟩)
    · exact hall β hmem

/-- The master cone-dense stage sequence `(rootSeq m, typeForm m)`. -/
private noncomputable def stageSeq : ℕ → State
  | 0 => initState
  | m + 1 => foldCanon (foldDecide (stageSeq m) (allFormulas m 1)) (allFormulas m 2)

private noncomputable def rootSeq (m : ℕ) : ℕ := (stageSeq m).1

private noncomputable def typeForm (m : ℕ) : Formula 1 := (stageSeq m).2

private def typeSet (m : ℕ) : Set ℕ := {t : ℕ | sat1 (typeForm m) t}

private lemma stageSeq_inv : ∀ m : ℕ, ConeDense (rootSeq m) (typeForm m)
  | 0 => initState_inv
  | m + 1 => (foldCanon_inv _ (foldDecide_inv _ (stageSeq_inv m)).1).1

private lemma typeSet_succ_subset (m : ℕ) : typeSet (m + 1) ⊆ typeSet m := by
  have h1 := foldDecide_inv (allFormulas m 1) (stageSeq_inv m)
  have h2 := foldCanon_inv (allFormulas m 2) h1.1
  exact fun t ht => h1.2.2.1 t (h2.2.2.1 t ht)

private lemma typeSet_anti {m₁ m₂ : ℕ} (h : m₁ ≤ m₂) : typeSet m₂ ⊆ typeSet m₁ := by
  induction h with
  | refl => exact Set.Subset.rfl
  | step _ ih => exact Set.Subset.trans (typeSet_succ_subset _) ih

private lemma typeSet_nonempty (m : ℕ) : (typeSet m).Nonempty :=
  coneDense_nonempty (stageSeq_inv m)

private lemma typeForm_complete (φ : Formula 1) :
    ∃ m : ℕ, (∀ t ∈ typeSet m, sat1 φ t) ∨ (∀ t ∈ typeSet m, ¬ sat1 φ t) := by
  obtain ⟨d, hd⟩ := exists_mem_allFormulas φ
  have h1 := foldDecide_inv (allFormulas d 1) (stageSeq_inv d)
  have h2 := foldCanon_inv (allFormulas d 2) h1.1
  refine ⟨d + 1, (h1.2.2.2 φ hd).imp ?_ ?_⟩
  · exact fun h t ht => h t (h2.2.2.1 t ht)
  · exact fun h t ht => h t (h2.2.2.1 t ht)

private lemma typeForm_canon (α : Formula 2) :
    ∃ m : ℕ, (∃ n : ℕ, ∀ t ∈ typeSet m, fnOf α t = n) ∨
      (∃ H : ℕ → ℕ, ∀ r : ℕ, ∀ t ∈ typeSet m, H r < t → r ≤ fnOf α t) := by
  obtain ⟨d, hd⟩ := exists_mem_allFormulas α
  have h1 := foldDecide_inv (allFormulas d 1) (stageSeq_inv d)
  have h2 := foldCanon_inv (allFormulas d 2) h1.1
  exact ⟨d + 1, h2.2.2.2 α hd⟩

end ConeDenseType

/-! ### Section 6: The countable single-generated Skolem-hull extension `B = Scl(p)` -/

section SclModel

private def inType (P : ℕ → Prop) : Prop :=
  ∃ m : ℕ, ∀ t ∈ typeSet m, P t

private lemma inType_mono {P Q : ℕ → Prop} (h : inType P) (hpq : ∀ t, P t → Q t) : inType Q :=
  let ⟨m, hm⟩ := h
  ⟨m, fun t ht => hpq t (hm t ht)⟩

private lemma inType_and {P Q : ℕ → Prop} (hp : inType P) (hq : inType Q) :
    inType (fun t => P t ∧ Q t) := by
  obtain ⟨m₁, h₁⟩ := hp
  obtain ⟨m₂, h₂⟩ := hq
  refine ⟨max m₁ m₂, fun t ht =>
    ⟨h₁ t (typeSet_anti (le_max_left _ _) ht), h₂ t (typeSet_anti (le_max_right _ _) ht)⟩⟩

private lemma not_inType_false : ¬ inType (fun _ => False) := by
  rintro ⟨m, hm⟩
  obtain ⟨t, ht⟩ := typeSet_nonempty m
  exact hm t ht

private lemma inType_or_not_of_formula (φ : Formula 1) (P : ℕ → Prop)
    (hφ : ∀ t : ℕ, sat1 φ t ↔ P t) : inType P ∨ inType (fun t => ¬ P t) := by
  obtain ⟨m, hm | hm⟩ := typeForm_complete φ
  · exact Or.inl ⟨m, fun t ht => (hφ t).mp (hm t ht)⟩
  · exact Or.inr ⟨m, fun t ht => mt (hφ t).mpr (hm t ht)⟩

/-- Pull back a `k`-variable formula along `k` definable functions `α : Fin k → Formula 2`
to a `1`-variable formula in `t`. -/
private def pullbackAux : ∀ (k : ℕ), Formula (k + 1) → (Fin k → Formula 2) → Formula 1
  | 0, ψ, _ => ψ
  | k + 1, ψ, α =>
    let ψ' : Formula (k + 1) :=
      fEx (fAnd ((fFnGraph (α (Fin.last k))).rename ![0, Fin.last (k + 1)]) ψ)
    pullbackAux k ψ' (Fin.init α)

private lemma pullbackAux_realize :
    ∀ (k : ℕ) (ψ : Formula (k + 1)) (α : Fin k → Formula 2) (t : ℕ),
      sat1 (pullbackAux k ψ α) t ↔
        ψ.Realize natArith (Fin.cons t (fun i => fnOf (α i) t))
  | 0, ψ, α, t => by
    simp only [pullbackAux, sat1]
    exact iff_of_eq (congrArg (ψ.Realize natArith)
      (funext fun i => Fin.cases rfl (fun j => j.elim0) i))
  | k + 1, ψ, α, t => by
    simp only [pullbackAux, pullbackAux_realize k, fEx_realize, fAnd_realize,
      formula_rename_realize]
    have h1 : ∀ y : ℕ,
        (fFnGraph (α (Fin.last k))).Realize natArith
          (Fin.snoc (Fin.cons t (fun i : Fin k => fnOf (Fin.init α i) t)) y ∘
            (![0, Fin.last (k + 1)] : Fin 2 → Fin (k + 2))) ↔
        y = fnOf (α (Fin.last k)) t := fun y => by
      rw [← fFnGraph_fnOf (α (Fin.last k)) t y]
      exact iff_of_eq (congrArg ((fFnGraph (α (Fin.last k))).Realize natArith)
        (funext fun i => Fin.cases (by simp) (fun j => Fin.cases (by simp) (fun l => l.elim0) j) i))
    simp only [h1, exists_eq_left]
    refine iff_of_eq (congrArg (ψ.Realize natArith) (funext fun i => ?_))
    refine Fin.cases (by simp) (fun j => ?_) i
    exact Fin.lastCases (Fin.snoc_last _ _) (fun l => Fin.snoc_castSucc _ _ l.succ) j

private def pullF {k : ℕ} (φ : Formula k) (α : Fin k → Formula 2) : Formula 1 :=
  pullbackAux k (φ.rename Fin.succ) α

private lemma pullF_realize {k : ℕ} (φ : Formula k) (α : Fin k → Formula 2) (t : ℕ) :
    sat1 (pullF φ α) t ↔ φ.Realize natArith (fun i => fnOf (α i) t) := by
  simp only [pullF, pullbackAux_realize, formula_rename_realize]
  rfl

/-- Pull back a `(k + 1)`-variable formula along `α : Fin k → Formula 2`, keeping the last
variable free as the second variable of a `Formula 2`. -/
private def pullbackAux2 : ∀ (k : ℕ), Formula (k + 2) → (Fin k → Formula 2) → Formula 2
  | 0, ψ, _ => ψ
  | k + 1, ψ, α =>
    let ψ' : Formula (k + 2) :=
      fEx (fAnd ((fFnGraph (α (Fin.last k))).rename ![0, Fin.last (k + 2)]) ψ)
    pullbackAux2 k ψ' (Fin.init α)

private lemma pullbackAux2_realize :
    ∀ (k : ℕ) (ψ : Formula (k + 2)) (α : Fin k → Formula 2) (t y : ℕ),
      (pullbackAux2 k ψ α).Realize natArith ![t, y] ↔
        ψ.Realize natArith (Fin.cons t (Fin.cons y (fun i => fnOf (α i) t)))
  | 0, ψ, _, t, y =>
    iff_of_eq (congrArg (ψ.Realize natArith)
      (funext fun i => Fin.cases rfl (fun j => Fin.cases rfl (fun l => l.elim0) j) i))
  | k + 1, ψ, α, t, y => by
    simp only [pullbackAux2, pullbackAux2_realize k, fEx_realize, fAnd_realize,
      formula_rename_realize]
    have h1 : ∀ z : ℕ,
        (fFnGraph (α (Fin.last k))).Realize natArith
          (Fin.snoc (Fin.cons t (Fin.cons y (fun i : Fin k => fnOf (Fin.init α i) t))) z ∘
            (![0, Fin.last (k + 2)] : Fin 2 → Fin (k + 3))) ↔
        z = fnOf (α (Fin.last k)) t := fun z => by
      rw [← fFnGraph_fnOf (α (Fin.last k)) t z]
      exact iff_of_eq (congrArg ((fFnGraph (α (Fin.last k))).Realize natArith)
        (funext fun i => Fin.cases (by simp) (fun j => Fin.cases (by simp) (fun l => l.elim0) j) i))
    simp only [h1, exists_eq_left]
    refine iff_of_eq (congrArg (ψ.Realize natArith) (funext fun i => ?_))
    refine Fin.cases (Fin.snoc_castSucc _ _ 0)
      (fun j => Fin.cases (Fin.snoc_castSucc _ _ 1) (fun l => ?_) j) i
    exact Fin.lastCases (Fin.snoc_last _ _) (fun r => Fin.snoc_castSucc _ _ r.succ.succ) l

private def pullF2 {k : ℕ} (φ : Formula (k + 1)) (α : Fin k → Formula 2) : Formula 2 :=
  pullbackAux2 k (φ.rename (Fin.lastCases 1 (fun i => i.succ.succ))) α

private lemma pullF2_realize {k : ℕ} (φ : Formula (k + 1)) (α : Fin k → Formula 2) (t y : ℕ) :
    (pullF2 φ α).Realize natArith ![t, y] ↔
      φ.Realize natArith (Fin.snoc (fun i => fnOf (α i) t) y) := by
  rw [pullF2, pullbackAux2_realize, formula_rename_realize]
  exact iff_of_eq (congrArg (φ.Realize natArith)
    (funext fun i => Fin.lastCases (by simp) (fun j => by simp) i))

private def constFn (n : ℕ) : Formula 2 := .equal (.var 1) (tNat n)

private def idFn : Formula 2 := .equal (.var 1) (.var 0)

private def addFn (α β : Formula 2) : Formula 2 :=
  pullF2 (.equal (.var 2) (.add (.var 0) (.var 1))) ![α, β]

private def mulFn (α β : Formula 2) : Formula 2 :=
  pullF2 (.equal (.var 2) (.mul (.var 0) (.var 1))) ![α, β]

private lemma fnOf_eq_of_unique {α : Formula 2} {t z : ℕ}
    (h : ∀ y : ℕ, α.Realize natArith ![t, y] ↔ y = z) : fnOf α t = z := by
  symm
  rw [← fFnGraph_fnOf, ← snoc_one_eq, fFnGraph_realize]
  simp only [snoc_one_eq, h]
  exact Or.inl ⟨trivial, fun y hy => ne_of_lt hy⟩

private lemma fnOf_constFn (n t : ℕ) : fnOf (constFn n) t = n :=
  fnOf_eq_of_unique fun y => by
    simp only [constFn, Formula.Realize, Term.eval, tNat_eval]
    rfl

private lemma fnOf_idFn (t : ℕ) : fnOf idFn t = t :=
  fnOf_eq_of_unique fun y => by simp [idFn, Formula.Realize, Term.eval]

private lemma fnOf_addFn (α β : Formula 2) (t : ℕ) :
    fnOf (addFn α β) t = fnOf α t + fnOf β t :=
  fnOf_eq_of_unique fun y => by
    rw [addFn, pullF2_realize]
    exact Iff.rfl

private lemma fnOf_mulFn (α β : Formula 2) (t : ℕ) :
    fnOf (mulFn α β) t = fnOf α t * fnOf β t :=
  fnOf_eq_of_unique fun y => by
    rw [mulFn, pullF2_realize]
    exact Iff.rfl

private def termFn {k : ℕ} (α : Fin k → Formula 2) : Term k → Formula 2
  | .var i => α i
  | .zero => constFn 0
  | .one => constFn 1
  | .add s₁ s₂ => addFn (termFn α s₁) (termFn α s₂)
  | .mul s₁ s₂ => mulFn (termFn α s₁) (termFn α s₂)

private lemma fnOf_termFn {k : ℕ} (α : Fin k → Formula 2) (t : ℕ) :
    ∀ s : Term k, fnOf (termFn α s) t = s.eval natArith (fun i => fnOf (α i) t)
  | .var _ => rfl
  | .zero => fnOf_constFn 0 t
  | .one => fnOf_constFn 1 t
  | .add s₁ s₂ => by
    simp [termFn, Term.eval, fnOf_addFn, fnOf_termFn α t s₁, fnOf_termFn α t s₂]
  | .mul s₁ s₂ => by
    simp [termFn, Term.eval, fnOf_mulFn, fnOf_termFn α t s₁, fnOf_termFn α t s₂]

private def sclRel (α β : Formula 2) : Prop :=
  inType (fun t => fnOf α t = fnOf β t)

private lemma sclRel_equiv : Equivalence sclRel :=
  ⟨fun _ => ⟨0, fun _ _ => rfl⟩,
   fun h => inType_mono h fun _ => Eq.symm,
   fun h₁ h₂ => inType_mono (inType_and h₁ h₂) fun _ ⟨e₁, e₂⟩ => e₁.trans e₂⟩

private def sclSetoid : Setoid (Formula 2) := ⟨sclRel, sclRel_equiv⟩

private abbrev SclCarrier : Type := Quotient sclSetoid

private lemma scl_countable : Countable SclCarrier := by
  have hF2 : Countable (Formula 2) := by
    let f : ℕ × ℕ → Formula 2 := fun p =>
      ((allFormulas p.1 2)[p.2]?).getD .falsum
    refine Function.Surjective.countable (f := f) fun α => ?_
    obtain ⟨d, hd⟩ := exists_mem_allFormulas α
    obtain ⟨idx, hidx, hget⟩ := List.getElem_of_mem hd
    exact ⟨(d, idx), by simp [f, hidx, hget]⟩
  exact Quotient.countable

private lemma sclAdd_wd (a₁ a₂ b₁ b₂ : Formula 2) (ha : sclSetoid.r a₁ b₁)
    (hb : sclSetoid.r a₂ b₂) : sclSetoid.r (addFn a₁ a₂) (addFn b₁ b₂) :=
  inType_mono (inType_and ha hb) fun t ⟨e₁, e₂⟩ => by
    simp [fnOf_addFn, e₁, e₂]

private lemma sclMul_wd (a₁ a₂ b₁ b₂ : Formula 2) (ha : sclSetoid.r a₁ b₁)
    (hb : sclSetoid.r a₂ b₂) : sclSetoid.r (mulFn a₁ a₂) (mulFn b₁ b₂) :=
  inType_mono (inType_and ha hb) fun t ⟨e₁, e₂⟩ => by
    simp [fnOf_mulFn, e₁, e₂]

private def sclAdd : SclCarrier → SclCarrier → SclCarrier :=
  Quotient.map₂ addFn (fun a₁ b₁ ha a₂ b₂ hb => sclAdd_wd a₁ a₂ b₁ b₂ ha hb)

private def sclMul : SclCarrier → SclCarrier → SclCarrier :=
  Quotient.map₂ mulFn (fun a₁ b₁ ha a₂ b₂ hb => sclMul_wd a₁ a₂ b₁ b₂ ha hb)

private def sclZero : SclCarrier := Quotient.mk sclSetoid (constFn 0)

private def sclOne : SclCarrier := Quotient.mk sclSetoid (constFn 1)

private lemma scl_add_assoc (x y z : SclCarrier) :
    sclAdd (sclAdd x y) z = sclAdd x (sclAdd y z) := by
  refine Quotient.inductionOn₃ x y z fun a b c => Quotient.sound ⟨0, fun t _ => ?_⟩
  simp [fnOf_addFn, add_assoc]

private lemma scl_add_comm (x y : SclCarrier) : sclAdd x y = sclAdd y x := by
  refine Quotient.inductionOn₂ x y fun a b => Quotient.sound ⟨0, fun t _ => ?_⟩
  simp [fnOf_addFn, add_comm]

private lemma scl_zero_add (x : SclCarrier) : sclAdd sclZero x = x := by
  refine Quotient.inductionOn x fun a => Quotient.sound ⟨0, fun t _ => ?_⟩
  simp [fnOf_addFn, fnOf_constFn]

private lemma scl_add_zero (x : SclCarrier) : sclAdd x sclZero = x := by
  rw [scl_add_comm, scl_zero_add]

private lemma scl_mul_assoc (x y z : SclCarrier) :
    sclMul (sclMul x y) z = sclMul x (sclMul y z) := by
  refine Quotient.inductionOn₃ x y z fun a b c => Quotient.sound ⟨0, fun t _ => ?_⟩
  simp [fnOf_mulFn, mul_assoc]

private lemma scl_mul_comm (x y : SclCarrier) : sclMul x y = sclMul y x := by
  refine Quotient.inductionOn₂ x y fun a b => Quotient.sound ⟨0, fun t _ => ?_⟩
  simp [fnOf_mulFn, mul_comm]

private lemma scl_one_mul (x : SclCarrier) : sclMul sclOne x = x := by
  refine Quotient.inductionOn x fun a => Quotient.sound ⟨0, fun t _ => ?_⟩
  simp [fnOf_mulFn, fnOf_constFn]

private lemma scl_mul_one (x : SclCarrier) : sclMul x sclOne = x := by
  rw [scl_mul_comm, scl_one_mul]

private lemma scl_zero_mul (x : SclCarrier) : sclMul sclZero x = sclZero := by
  refine Quotient.inductionOn x fun a => Quotient.sound ⟨0, fun t _ => ?_⟩
  simp [fnOf_mulFn, fnOf_constFn]

private lemma scl_mul_zero (x : SclCarrier) : sclMul x sclZero = sclZero := by
  rw [scl_mul_comm, scl_zero_mul]

private lemma scl_left_distrib (x y z : SclCarrier) :
    sclMul x (sclAdd y z) = sclAdd (sclMul x y) (sclMul x z) := by
  refine Quotient.inductionOn₃ x y z fun a b c => Quotient.sound ⟨0, fun t _ => ?_⟩
  simp [fnOf_mulFn, fnOf_addFn, left_distrib]

private lemma scl_right_distrib (x y z : SclCarrier) :
    sclMul (sclAdd x y) z = sclAdd (sclMul x z) (sclMul y z) := by
  refine Quotient.inductionOn₃ x y z fun a b c => Quotient.sound ⟨0, fun t _ => ?_⟩
  simp [fnOf_mulFn, fnOf_addFn, right_distrib]

private def iterOp {α : Type*} (z : α) (op : α → α → α) : ℕ → α → α
  | 0, _ => z
  | k + 1, x => op (iterOp z op k x) x

private abbrev sclCommSemiring : CommSemiring SclCarrier where
  add := sclAdd
  add_assoc := scl_add_assoc
  zero := sclZero
  zero_add := scl_zero_add
  add_zero := scl_add_zero
  nsmul := iterOp sclZero sclAdd
  nsmul_zero _ := rfl
  nsmul_succ _ _ := rfl
  add_comm := scl_add_comm
  mul := sclMul
  left_distrib := scl_left_distrib
  right_distrib := scl_right_distrib
  zero_mul := scl_zero_mul
  mul_zero := scl_mul_zero
  mul_assoc := scl_mul_assoc
  one := sclOne
  one_mul := scl_one_mul
  mul_one := scl_mul_one
  npow := iterOp sclOne sclMul
  npow_zero _ := rfl
  npow_succ _ _ := rfl
  mul_comm := scl_mul_comm

private lemma sclLe_wd (a₁ a₂ b₁ b₂ : Formula 2) (ha : sclSetoid.r a₁ b₁)
    (hb : sclSetoid.r a₂ b₂) :
    inType (fun t => fnOf a₁ t ≤ fnOf a₂ t) = inType (fun t => fnOf b₁ t ≤ fnOf b₂ t) := by
  refine propext ⟨fun h => ?_, fun h => ?_⟩
  · exact inType_mono (inType_and h (inType_and ha hb)) fun t ⟨hle, e₁, e₂⟩ => e₁ ▸ e₂ ▸ hle
  · exact inType_mono (inType_and h (inType_and ha hb)) fun t ⟨hle, e₁, e₂⟩ =>
      e₁.symm ▸ e₂.symm ▸ hle

private def sclLe : SclCarrier → SclCarrier → Prop :=
  Quotient.lift₂ (fun a b => inType (fun t => fnOf a t ≤ fnOf b t)) sclLe_wd

private lemma sclLe_refl (x : SclCarrier) : sclLe x x :=
  Quotient.inductionOn x fun _ => ⟨0, fun _ _ => le_rfl⟩

private lemma sclLe_trans (x y z : SclCarrier) (hxy : sclLe x y) (hyz : sclLe y z) : sclLe x z := by
  revert hxy hyz
  exact Quotient.inductionOn₃ x y z fun _ _ _ h₁ h₂ =>
    inType_mono (inType_and h₁ h₂) fun _ ⟨e₁, e₂⟩ => le_trans e₁ e₂

private lemma sclLe_antisymm (x y : SclCarrier) (hxy : sclLe x y) (hyx : sclLe y x) : x = y := by
  revert hxy hyx
  exact Quotient.inductionOn₂ x y fun _ _ h₁ h₂ =>
    Quotient.sound (inType_mono (inType_and h₁ h₂) fun _ ⟨e₁, e₂⟩ => le_antisymm e₁ e₂)

private lemma sclLe_total (x y : SclCarrier) : sclLe x y ∨ sclLe y x := by
  refine Quotient.inductionOn₂ x y fun a b => ?_
  rcases inType_or_not_of_formula (pullF (fLe (.var 0) (.var 1)) ![a, b])
      (fun t => fnOf a t ≤ fnOf b t)
      (fun t => by simp [pullF_realize, Term.eval]) with h | h
  · exact Or.inl h
  · exact Or.inr (inType_mono h fun _ hnot => le_of_not_ge hnot)

private noncomputable abbrev sclLinearOrder : LinearOrder SclCarrier where
  le := sclLe
  le_refl := sclLe_refl
  le_trans := sclLe_trans
  le_antisymm := sclLe_antisymm
  le_total := sclLe_total
  toDecidableLE := Classical.decRel sclLe

/-- The countable prime Skolem-hull model `B` generated by the cone-dense type. -/
private noncomputable def modelB : Arithmetic.{0} where
  Carrier := SclCarrier
  semiring := sclCommSemiring
  order := sclLinearOrder

private def mkB (α : Formula 2) : modelB.Carrier := Quotient.mk sclSetoid α

private def embedB (n : ℕ) : modelB.Carrier := mkB (constFn n)

private def genB : modelB.Carrier := mkB idFn

private lemma modelB_lt_iff (α β : Formula 2) :
    mkB α < mkB β ↔ inType (fun t => fnOf α t < fnOf β t) := by
  rw [lt_iff_le_and_ne]
  constructor
  · rintro ⟨hle, hne⟩
    rcases inType_or_not_of_formula (pullF (.equal (.var 0) (.var 1)) ![α, β])
        (fun t => fnOf α t = fnOf β t)
        (fun t => by simp [pullF_realize, Formula.Realize, Term.eval]) with heq | hneq
    · exact absurd (Quotient.sound heq) hne
    · exact inType_mono (inType_and hle hneq) fun _ ⟨h1, h2⟩ => lt_of_le_of_ne h1 h2
  · intro hlt
    refine ⟨inType_mono hlt fun _ => le_of_lt, fun heq => ?_⟩
    have heq' : inType (fun t => fnOf α t = fnOf β t) := Quotient.exact heq
    exact not_inType_false (inType_mono (inType_and hlt heq') fun _ ⟨h1, h2⟩ => ne_of_lt h1 h2)

private lemma modelB_term_eval {k : ℕ} (α : Fin k → Formula 2) :
    ∀ s : Term k, s.eval modelB (fun i => mkB (α i)) = mkB (termFn α s)
  | .var _ => rfl
  | .zero => rfl
  | .one => rfl
  | .add s₁ s₂ => by
    simp only [Term.eval, modelB_term_eval α s₁, modelB_term_eval α s₂, termFn]
    rfl
  | .mul s₁ s₂ => by
    simp only [Term.eval, modelB_term_eval α s₁, modelB_term_eval α s₂, termFn]
    rfl

/-- Truth lemma for the Skolem-hull model `modelB`. -/
private lemma modelB_realize :
    ∀ {k : ℕ} (φ : Formula k) (α : Fin k → Formula 2),
      φ.Realize modelB (fun i => mkB (α i)) ↔
        inType (fun t => φ.Realize natArith (fun i => fnOf (α i) t))
  | _, .falsum, _ => ⟨False.elim, fun h => absurd h not_inType_false⟩
  | _, .equal s₁ s₂, α => by
    simp only [Formula.Realize, modelB_term_eval]
    refine ⟨fun h => ?_, fun h => Quotient.sound ?_⟩
    · exact inType_mono (Quotient.exact h) fun t ht => by
        rwa [fnOf_termFn, fnOf_termFn] at ht
    · exact inType_mono h fun t ht => by
        rwa [fnOf_termFn, fnOf_termFn]
  | _, .less s₁ s₂, α => by
    simp only [Formula.Realize, modelB_term_eval, modelB_lt_iff, fnOf_termFn]
  | _, .imp φ ψ, α => by
    simp only [Formula.Realize, modelB_realize φ α, modelB_realize ψ α]
    constructor
    · intro h
      rcases inType_or_not_of_formula (pullF φ α) _ (pullF_realize φ α) with hφ | hnφ
      · exact inType_mono (h hφ) fun _ hq _ => hq
      · exact inType_mono hnφ fun _ hnp hp => absurd hp hnp
    · intro h hφ
      exact inType_mono (inType_and h hφ) fun _ ⟨hpq, hp⟩ => hpq hp
  | k, .all φ, α => by
    simp only [Formula.Realize]
    constructor
    · intro h
      rcases inType_or_not_of_formula (pullF (.all φ) α) _ (pullF_realize (.all φ) α) with
        hall | hnall
      · exact hall
      · let β : Formula 2 := fNot (pullF2 φ α)
        have hβ := h (mkB β)
        have hsnoc : Fin.snoc (fun i => mkB (α i)) (mkB β) =
            fun i => mkB (Fin.snoc (α := fun _ => Formula 2) α β i) :=
          funext fun i => Fin.lastCases (by simp) (fun j => by simp) i
        rw [hsnoc, modelB_realize φ (Fin.snoc (α := fun _ => Formula 2) α β)] at hβ
        refine False.elim (not_inType_false
          (inType_mono (inType_and hnall hβ) fun t ⟨hn, hp⟩ => ?_))
        simp only [Formula.Realize, not_forall] at hn
        have hex : ∃ y : ℕ, β.Realize natArith ![t, y] := by
          obtain ⟨y, hy⟩ := hn
          exact ⟨y, mt (pullF2_realize φ α t y).mp hy⟩
        have hspec : (fFnGraph β).Realize natArith ![t, fnOf β t] :=
          (fFnGraph_fnOf β t _).mpr rfl
        rw [← snoc_one_eq, fFnGraph_realize] at hspec
        simp only [snoc_one_eq] at hspec
        have hnotφ : ¬ φ.Realize natArith (Fin.snoc (fun i => fnOf (α i) t) (fnOf β t)) := by
          rcases hspec with ⟨hβt, -⟩ | ⟨hne, -⟩
          · exact mt (pullF2_realize φ α t (fnOf β t)).mpr hβt
          · exact absurd hex hne
        have hfn : (fun i : Fin (k + 1) => fnOf (Fin.snoc (α := fun _ => Formula 2) α β i) t) =
            Fin.snoc (fun i => fnOf (α i) t) (fnOf β t) :=
          funext fun i => Fin.lastCases (by simp) (fun j => by simp) i
        rw [hfn] at hp
        exact hnotφ hp
    · intro h x
      refine Quotient.inductionOn x fun β => ?_
      change φ.Realize modelB (Fin.snoc (fun i => mkB (α i)) (mkB β))
      have hsnoc : Fin.snoc (fun i => mkB (α i)) (mkB β) =
          fun i => mkB (Fin.snoc (α := fun _ => Formula 2) α β i) :=
        funext fun i => Fin.lastCases (by simp) (fun j => by simp) i
      rw [hsnoc, modelB_realize φ (Fin.snoc (α := fun _ => Formula 2) α β)]
      refine inType_mono h fun t ht => ?_
      have hfn : (fun i : Fin (k + 1) => fnOf (Fin.snoc (α := fun _ => Formula 2) α β i) t) =
          Fin.snoc (fun i => fnOf (α i) t) (fnOf β t) :=
        funext fun i => Fin.lastCases (by simp) (fun j => by simp) i
      rw [hfn]
      exact ht (fnOf β t)

private lemma isElementaryEnd_embedB : IsElementaryEnd natArith modelB embedB := by
  refine ⟨fun k φ a => ?_, fun n y hy => ?_⟩
  · change φ.Realize natArith a ↔ φ.Realize modelB (fun i => mkB (constFn (a i)))
    rw [modelB_realize]
    simp only [fnOf_constFn]
    exact ⟨fun h => ⟨0, fun _ _ => h⟩, fun ⟨m, hm⟩ =>
      let ⟨t, ht⟩ := typeSet_nonempty m
      hm t ht⟩
  · revert hy
    refine Quotient.inductionOn y fun α hlt => ?_
    change mkB α < mkB (constFn n) at hlt
    rw [modelB_lt_iff] at hlt
    have hfin : ∀ r : ℕ,
        inType (fun t => fnOf α t < r) → ∃ q < r, inType (fun t => fnOf α t = q) := by
      intro r
      induction r with
      | zero => intro h; exact absurd (inType_mono h fun _ hr => by omega) not_inType_false
      | succ r ih =>
        intro h
        rcases inType_or_not_of_formula (pullF (.equal (.var 0) (tNat r)) ![α])
            (fun t => fnOf α t = r)
            (fun t => by simp [pullF_realize, Formula.Realize, Term.eval, tNat_eval]) with
          heq | hne
        · exact ⟨r, Nat.lt_succ_self r, heq⟩
        · obtain ⟨q, hqr, hq⟩ := ih (inType_mono (inType_and h hne) fun _ ⟨h1, h2⟩ => by omega)
          exact ⟨q, Nat.lt_succ_of_lt hqr, hq⟩
    obtain ⟨q, -, hq⟩ := hfin n (by simpa [fnOf_constFn] using hlt)
    refine ⟨q, Quotient.sound (inType_mono hq fun t ht => (fnOf_constFn q t).trans ht.symm)⟩

/-- Every element of `modelB` is singleton-definable from the single generator `genB`. -/
private lemma modelB_single_generated (x : modelB.Carrier) :
    DefinableOver modelB {genB} {x} := by
  refine Quotient.inductionOn x fun α => ?_
  refine ⟨1, fFnGraph α, ![genB], fun i => Fin.cases rfl (fun j => j.elim0) i, fun y => ?_⟩
  refine Quotient.inductionOn y fun β => ?_
  change (mkB β = mkB α) ↔ (fFnGraph α).Realize modelB (Fin.snoc ![mkB idFn] (mkB β))
  have hsnoc : Fin.snoc ![mkB idFn] (mkB β) = fun i => mkB (![idFn, β] i) := by
    funext i
    refine Fin.cases rfl (fun j => ?_) i
    exact Fin.cases rfl (fun k => k.elim0) j
  rw [hsnoc, modelB_realize]
  constructor
  · intro heq
    refine inType_mono (Quotient.exact heq) fun t ht => ?_
    have hfn : (fun i : Fin 2 => fnOf (![idFn, β] i) t) = ![t, fnOf β t] := by
      funext i
      refine Fin.cases (fnOf_idFn t) (fun j => ?_) i
      exact Fin.cases rfl (fun k => k.elim0) j
    rw [hfn, fFnGraph_fnOf]
    exact ht
  · intro h
    refine Quotient.sound (inType_mono h fun t ht => ?_)
    have hfn : (fun i : Fin 2 => fnOf (![idFn, β] i) t) = ![t, fnOf β t] := by
      funext i
      refine Fin.cases (fnOf_idFn t) (fun j => ?_) i
      exact Fin.cases rfl (fun k => k.elim0) j
    rw [hfn, fFnGraph_fnOf] at ht
    exact ht

end SclModel

/-! ### Section 7: Ultrapowers of `ℕ`, tensor-ultrapower amalgams, and `2^ℵ₀` non-uniqueness -/

section UltrapowerAmalgams

private def ultraRel {I : Type} (W : Ultrafilter I) (f g : I → ℕ) : Prop :=
  {i : I | f i = g i} ∈ (W : Filter I)

private lemma ultraRel_equiv {I : Type} (W : Ultrafilter I) : Equivalence (ultraRel W) :=
  ⟨fun _ => Filter.mem_of_superset Filter.univ_mem fun _ _ => rfl,
   fun h => Filter.mem_of_superset h fun _ => Eq.symm,
   fun h₁ h₂ => Filter.mem_of_superset (Filter.inter_mem h₁ h₂)
     fun _ ⟨(e₁ : _ = _), (e₂ : _ = _)⟩ => e₁.trans e₂⟩

private def ultraSetoid {I : Type} (W : Ultrafilter I) : Setoid (I → ℕ) :=
  ⟨ultraRel W, ultraRel_equiv W⟩

private abbrev UltraCarrier (I : Type) (W : Ultrafilter I) : Type :=
  Quotient (ultraSetoid W)

private lemma ultraAdd_wd {I : Type} (W : Ultrafilter I) {f₁ g₁ f₂ g₂ : I → ℕ}
    (h₁ : (ultraSetoid W).r f₁ g₁) (h₂ : (ultraSetoid W).r f₂ g₂) :
    (ultraSetoid W).r (fun i => f₁ i + f₂ i) (fun i => g₁ i + g₂ i) :=
  Filter.mem_of_superset (Filter.inter_mem h₁ h₂) fun _ ⟨e₁, e₂⟩ => congrArg₂ (· + ·) e₁ e₂

private lemma ultraMul_wd {I : Type} (W : Ultrafilter I) {f₁ g₁ f₂ g₂ : I → ℕ}
    (h₁ : (ultraSetoid W).r f₁ g₁) (h₂ : (ultraSetoid W).r f₂ g₂) :
    (ultraSetoid W).r (fun i => f₁ i * f₂ i) (fun i => g₁ i * g₂ i) :=
  Filter.mem_of_superset (Filter.inter_mem h₁ h₂) fun _ ⟨e₁, e₂⟩ => congrArg₂ (· * ·) e₁ e₂

private def ultraAdd {I : Type} (W : Ultrafilter I) :
    UltraCarrier I W → UltraCarrier I W → UltraCarrier I W :=
  Quotient.map₂ (fun f g i => f i + g i) (fun _ _ h₁ _ _ h₂ => ultraAdd_wd W h₁ h₂)

private def ultraMul {I : Type} (W : Ultrafilter I) :
    UltraCarrier I W → UltraCarrier I W → UltraCarrier I W :=
  Quotient.map₂ (fun f g i => f i * g i) (fun _ _ h₁ _ _ h₂ => ultraMul_wd W h₁ h₂)

private def ultraConst {I : Type} (W : Ultrafilter I) (n : ℕ) : UltraCarrier I W :=
  Quotient.mk (ultraSetoid W) fun _ => n

private abbrev ultraCommSemiring (I : Type) (W : Ultrafilter I) :
    CommSemiring (UltraCarrier I W) where
  add := ultraAdd W
  add_assoc x y z := Quotient.inductionOn₃ x y z fun f g h =>
    Quotient.sound (Filter.Eventually.of_forall fun i => add_assoc (f i) (g i) (h i))
  zero := ultraConst W 0
  zero_add x := Quotient.inductionOn x fun f =>
    Quotient.sound (Filter.Eventually.of_forall fun i => zero_add (f i))
  add_zero x := Quotient.inductionOn x fun f =>
    Quotient.sound (Filter.Eventually.of_forall fun i => add_zero (f i))
  nsmul := iterOp (ultraConst W 0) (ultraAdd W)
  nsmul_zero _ := rfl
  nsmul_succ _ _ := rfl
  add_comm x y := Quotient.inductionOn₂ x y fun f g =>
    Quotient.sound (Filter.Eventually.of_forall fun i => add_comm (f i) (g i))
  mul := ultraMul W
  left_distrib x y z := Quotient.inductionOn₃ x y z fun f g h =>
    Quotient.sound (Filter.Eventually.of_forall fun i => left_distrib (f i) (g i) (h i))
  right_distrib x y z := Quotient.inductionOn₃ x y z fun f g h =>
    Quotient.sound (Filter.Eventually.of_forall fun i => right_distrib (f i) (g i) (h i))
  zero_mul x := Quotient.inductionOn x fun f =>
    Quotient.sound (Filter.Eventually.of_forall fun i => zero_mul (f i))
  mul_zero x := Quotient.inductionOn x fun f =>
    Quotient.sound (Filter.Eventually.of_forall fun i => mul_zero (f i))
  mul_assoc x y z := Quotient.inductionOn₃ x y z fun f g h =>
    Quotient.sound (Filter.Eventually.of_forall fun i => mul_assoc (f i) (g i) (h i))
  one := ultraConst W 1
  one_mul x := Quotient.inductionOn x fun f =>
    Quotient.sound (Filter.Eventually.of_forall fun i => one_mul (f i))
  mul_one x := Quotient.inductionOn x fun f =>
    Quotient.sound (Filter.Eventually.of_forall fun i => mul_one (f i))
  npow := iterOp (ultraConst W 1) (ultraMul W)
  npow_zero _ := rfl
  npow_succ _ _ := rfl
  mul_comm x y := Quotient.inductionOn₂ x y fun f g =>
    Quotient.sound (Filter.Eventually.of_forall fun i => mul_comm (f i) (g i))

private lemma ultraLe_wd {I : Type} (W : Ultrafilter I) (f₁ f₂ g₁ g₂ : I → ℕ)
    (h₁ : (ultraSetoid W).r f₁ g₁) (h₂ : (ultraSetoid W).r f₂ g₂) :
    ({i : I | f₁ i ≤ f₂ i} ∈ (W : Filter I)) = ({i : I | g₁ i ≤ g₂ i} ∈ (W : Filter I)) :=
  propext ⟨fun h => Filter.mem_of_superset (Filter.inter_mem h (Filter.inter_mem h₁ h₂))
      fun i ⟨hle, e₁, e₂⟩ => by
        change g₁ i ≤ g₂ i
        exact le_of_eq_of_le (Eq.symm e₁) (le_trans hle (le_of_eq e₂)),
    fun h => Filter.mem_of_superset (Filter.inter_mem h (Filter.inter_mem h₁ h₂))
      fun i ⟨hle, e₁, e₂⟩ => by
        change f₁ i ≤ f₂ i
        exact le_of_eq_of_le e₁ (le_trans hle (le_of_eq (Eq.symm e₂)))⟩

private def ultraLe {I : Type} (W : Ultrafilter I) :
    UltraCarrier I W → UltraCarrier I W → Prop :=
  Quotient.lift₂ (fun f g => {i : I | f i ≤ g i} ∈ (W : Filter I)) (ultraLe_wd W)

private lemma ultraLe_total {I : Type} (W : Ultrafilter I) (x y : UltraCarrier I W) :
    ultraLe W x y ∨ ultraLe W y x := by
  refine Quotient.inductionOn₂ x y fun f g => ?_
  rcases Ultrafilter.mem_or_compl_mem W {i : I | f i ≤ g i} with h | hc
  · exact Or.inl h
  · refine Or.inr (Filter.mem_of_superset hc fun i hnot => ?_)
    exact Nat.le_of_not_le hnot

private lemma ultraLe_refl {I : Type} (W : Ultrafilter I) (x : UltraCarrier I W) :
    ultraLe W x x :=
  Quotient.inductionOn x fun f =>
    Filter.mem_of_superset Filter.univ_mem fun i _ => Nat.le_refl (f i)

private lemma ultraLe_trans {I : Type} (W : Ultrafilter I) (x y z : UltraCarrier I W)
    (hxy : ultraLe W x y) (hyz : ultraLe W y z) : ultraLe W x z := by
  revert hxy hyz
  exact Quotient.inductionOn₃ x y z fun _ _ _ h₁ h₂ =>
    Filter.mem_of_superset (Filter.inter_mem h₁ h₂) fun _ ⟨e₁, e₂⟩ => Nat.le_trans e₁ e₂

private lemma ultraLe_antisymm {I : Type} (W : Ultrafilter I) (x y : UltraCarrier I W)
    (hxy : ultraLe W x y) (hyx : ultraLe W y x) : x = y := by
  revert hxy hyx
  exact Quotient.inductionOn₂ x y fun _ _ h₁ h₂ =>
    Quotient.sound (Filter.mem_of_superset (Filter.inter_mem h₁ h₂)
      fun _ ⟨e₁, e₂⟩ => Nat.le_antisymm e₁ e₂)

private noncomputable abbrev ultraLinearOrder (I : Type) (W : Ultrafilter I) :
    LinearOrder (UltraCarrier I W) where
  le := ultraLe W
  le_refl := ultraLe_refl W
  le_trans := ultraLe_trans W
  le_antisymm := ultraLe_antisymm W
  le_total := ultraLe_total W
  toDecidableLE := Classical.decRel (ultraLe W)

private noncomputable def ultraArith (I : Type) (W : Ultrafilter I) : Arithmetic.{0} where
  Carrier := UltraCarrier I W
  semiring := ultraCommSemiring I W
  order := ultraLinearOrder I W

private def mkU {I : Type} (W : Ultrafilter I) (f : I → ℕ) : (ultraArith I W).Carrier :=
  Quotient.mk (ultraSetoid W) f

private lemma ultra_lt_iff {I : Type} (W : Ultrafilter I) (f g : I → ℕ) :
    mkU W f < mkU W g ↔ {i : I | f i < g i} ∈ (W : Filter I) := by
  rw [lt_iff_le_and_ne]
  constructor
  · rintro ⟨hle, hne⟩
    have hle' : {i : I | f i ≤ g i} ∈ (W : Filter I) := hle
    have hneq : {i : I | f i = g i}ᶜ ∈ (W : Filter I) :=
      (Ultrafilter.mem_or_compl_mem W _).resolve_left fun heq => hne (Quotient.sound heq)
    exact Filter.mem_of_superset (Filter.inter_mem hle' hneq)
      fun _ ⟨h1, h2⟩ => Nat.lt_of_le_of_ne h1 h2
  · intro hlt
    refine ⟨Filter.mem_of_superset hlt fun _ h => Nat.le_of_lt h, fun heq => ?_⟩
    have heq' : {i : I | f i = g i} ∈ (W : Filter I) := Quotient.exact heq
    obtain ⟨_, h1, h2⟩ := Filter.nonempty_of_mem (Filter.inter_mem hlt heq')
    exact Nat.ne_of_lt h1 h2

private lemma ultra_term_eval {I : Type} (W : Ultrafilter I) {k : ℕ} (f : Fin k → I → ℕ) :
    ∀ s : Term k, s.eval (ultraArith I W) (fun l => mkU W (f l)) =
      mkU W (fun i => s.eval natArith (fun l => f l i))
  | .var _ => rfl
  | .zero => rfl
  | .one => rfl
  | .add s₁ s₂ => by
    simp only [Term.eval, ultra_term_eval W f s₁, ultra_term_eval W f s₂]
    rfl
  | .mul s₁ s₂ => by
    simp only [Term.eval, ultra_term_eval W f s₁, ultra_term_eval W f s₂]
    rfl

/-- Los's theorem for ultrapowers of `natArith`. -/
private lemma ultra_realize {I : Type} (W : Ultrafilter I) :
    ∀ {k : ℕ} (φ : Formula k) (f : Fin k → I → ℕ),
      φ.Realize (ultraArith I W) (fun l => mkU W (f l)) ↔
        {i : I | φ.Realize natArith (fun l => f l i)} ∈ (W : Filter I)
  | _, .falsum, _ => ⟨False.elim, fun h => by
      obtain ⟨_, hi⟩ := Filter.nonempty_of_mem h
      exact hi⟩
  | _, .equal s₁ s₂, f => by
    simp only [Formula.Realize, ultra_term_eval]
    exact ⟨fun h => Quotient.exact h, fun h => Quotient.sound h⟩
  | _, .less s₁ s₂, f => by
    simp only [Formula.Realize, ultra_term_eval]
    exact ultra_lt_iff W _ _
  | _, .imp φ ψ, f => by
    simp only [Formula.Realize, ultra_realize W φ f, ultra_realize W ψ f]
    constructor
    · intro h
      rcases Ultrafilter.mem_or_compl_mem W {i | φ.Realize natArith (fun l => f l i)} with
        hφ | hnφ
      · exact Filter.mem_of_superset (h hφ) fun _ hq _ => hq
      · exact Filter.mem_of_superset hnφ fun _ hnp hp => absurd hp hnp
    · intro h hφ
      exact Filter.mem_of_superset (Filter.inter_mem h hφ) fun _ ⟨hpq, hp⟩ => hpq hp
  | k, .all φ, f => by
    simp only [Formula.Realize]
    constructor
    · intro h
      by_contra hnot
      have hc : {i : I | ∃ y : ℕ, ¬ φ.Realize natArith (Fin.snoc (fun l => f l i) y)} ∈
          (W : Filter I) := by
        have := (Ultrafilter.mem_or_compl_mem W _).resolve_left hnot
        refine Filter.mem_of_superset this fun i hi => ?_
        simpa [not_forall] using hi
      let g : I → ℕ := fun i =>
        letI := Classical.dec (∃ y : ℕ, ¬ φ.Realize natArith (Fin.snoc (fun l => f l i) y))
        if hex : ∃ y : ℕ, ¬ φ.Realize natArith (Fin.snoc (fun l => f l i) y) then
          Classical.choose hex else 0
      have hg := h (mkU W g)
      have hsnoc : Fin.snoc (fun l => mkU W (f l)) (mkU W g) =
          fun l => mkU W (Fin.snoc (α := fun _ => I → ℕ) f g l) :=
        funext fun l => Fin.lastCases (by simp) (fun j => by simp) l
      rw [hsnoc, ultra_realize W φ (Fin.snoc (α := fun _ => I → ℕ) f g)] at hg
      obtain ⟨i, hi₁, hi₂⟩ := Filter.nonempty_of_mem (Filter.inter_mem hc hg)
      have hfn : (fun l : Fin (k + 1) => Fin.snoc (α := fun _ => I → ℕ) f g l i) =
          Fin.snoc (fun l => f l i) (g i) :=
        funext fun l => Fin.lastCases (by simp) (fun j => by simp) l
      have hi₂' : φ.Realize natArith (fun l => Fin.snoc (α := fun _ => I → ℕ) f g l i) := hi₂
      rw [hfn] at hi₂'
      have hgi : ¬ φ.Realize natArith (Fin.snoc (fun l => f l i) (g i)) := by
        have hgd : g i = Classical.choose hi₁ := dif_pos hi₁
        rw [hgd]
        exact Classical.choose_spec hi₁
      exact hgi hi₂'
    · intro h x
      refine Quotient.inductionOn x fun g => ?_
      change φ.Realize (ultraArith I W) (Fin.snoc (fun l => mkU W (f l)) (mkU W g))
      have hsnoc : Fin.snoc (fun l => mkU W (f l)) (mkU W g) =
          fun l => mkU W (Fin.snoc (α := fun _ => I → ℕ) f g l) :=
        funext fun l => Fin.lastCases (by simp) (fun j => by simp) l
      rw [hsnoc, ultra_realize W φ (Fin.snoc (α := fun _ => I → ℕ) f g)]
      refine Filter.mem_of_superset h fun i hi => ?_
      change φ.Realize natArith (fun l => Fin.snoc (α := fun _ => I → ℕ) f g l i)
      have hfn : (fun l : Fin (k + 1) => Fin.snoc (α := fun _ => I → ℕ) f g l i) =
          Fin.snoc (fun l => f l i) (g i) :=
        funext fun l => Fin.lastCases (by simp) (fun j => by simp) l
      rw [hfn]
      exact hi (g i)

private lemma ultra_finite_choice {I : Type} (W : Ultrafilter I) {f : I → ℕ} {n : ℕ}
    (h : {i : I | f i < n} ∈ (W : Filter I)) :
    ∃ q < n, {i : I | f i = q} ∈ (W : Filter I) := by
  induction n with
  | zero =>
    obtain ⟨i, hi⟩ := Filter.nonempty_of_mem h
    exact absurd hi (Nat.not_lt_zero _)
  | succ n ih =>
    rcases Ultrafilter.mem_or_compl_mem W {i : I | f i = n} with heq | hne
    · exact ⟨n, Nat.lt_succ_self n, heq⟩
    · obtain ⟨q, hqn, hq⟩ := ih (Filter.mem_of_superset (Filter.inter_mem h hne)
        fun _ ⟨h1, h2⟩ => Nat.lt_of_le_of_ne (Nat.lt_succ_iff.mp h1) h2)
      exact ⟨q, Nat.lt_succ_of_lt hqn, hq⟩

private lemma ultra_isElementaryEnd {I : Type} (W : Ultrafilter I) :
    IsElementaryEnd natArith (ultraArith I W) (ultraConst W) := by
  refine ⟨fun k φ a => ?_, fun n y hy => ?_⟩
  · change φ.Realize natArith a ↔ φ.Realize (ultraArith I W) (fun l => mkU W fun _ => a l)
    rw [ultra_realize]
    exact ⟨fun h => Filter.mem_of_superset Filter.univ_mem fun _ _ => h,
      fun h => let ⟨_, hi⟩ := Filter.nonempty_of_mem h; hi⟩
  · revert hy
    refine Quotient.inductionOn y fun f hlt => ?_
    change mkU W f < mkU W (fun _ => n) at hlt
    rw [ultra_lt_iff] at hlt
    obtain ⟨q, -, hq⟩ := ultra_finite_choice W hlt
    exact ⟨q, (Quotient.sound hq).symm⟩

private lemma exists_free_ultrafilter_on {E : Set ℕ} (hE : NatCofinal E) :
    ∃ V : Ultrafilter ℕ, E ∈ (V : Filter ℕ) ∧ (V : Filter ℕ) ≤ Filter.atTop := by
  have hne : (Filter.principal E ⊓ Filter.atTop).NeBot := by
    rw [Filter.inf_neBot_iff]
    intro s hs t ht
    rw [Filter.mem_principal] at hs
    rw [Filter.mem_atTop_sets] at ht
    obtain ⟨N, hN⟩ := ht
    obtain ⟨x, hxE, hxN⟩ := hE N
    exact ⟨x, hs hxE, hN x (le_of_lt hxN)⟩
  obtain ⟨V, hV⟩ := Ultrafilter.exists_le (Filter.principal E ⊓ Filter.atTop)
  have hVE : E ∈ (V : Filter ℕ) :=
    (le_trans hV inf_le_left) (Filter.mem_principal_self E)
  exact ⟨V, hVE, le_trans hV inf_le_right⟩

/-- Dependent tensor product of ultrafilters: `S ∈ tensorUF U V` iff
`{m | {t | (m, t) ∈ S} ∈ V m} ∈ U`. -/
private def tensorFilter (U : Ultrafilter ℕ) (V : ℕ → Ultrafilter ℕ) : Filter (ℕ × ℕ) where
  sets := {S | {m : ℕ | {t : ℕ | (m, t) ∈ S} ∈ (V m : Filter ℕ)} ∈ (U : Filter ℕ)}
  univ_sets := Filter.mem_of_superset Filter.univ_mem fun _ _ => Filter.univ_mem
  sets_of_superset hS hST := Filter.mem_of_superset hS fun _ hm =>
    Filter.mem_of_superset hm fun _ ht => hST ht
  inter_sets hS hT := Filter.mem_of_superset (Filter.inter_mem hS hT) fun _ ⟨hs, ht⟩ =>
    Filter.inter_mem hs ht

private lemma tensorFilter_neBot (U : Ultrafilter ℕ) (V : ℕ → Ultrafilter ℕ) :
    (tensorFilter U V).NeBot := by
  refine ⟨fun hbot => ?_⟩
  have hempty : (∅ : Set (ℕ × ℕ)) ∈ tensorFilter U V := Filter.empty_mem_iff_bot.mpr hbot
  have hU : {m : ℕ | {t : ℕ | (m, t) ∈ (∅ : Set (ℕ × ℕ))} ∈ (V m : Filter ℕ)} ∈
      (U : Filter ℕ) := hempty
  obtain ⟨m, hm⟩ := Filter.nonempty_of_mem hU
  obtain ⟨_, ht⟩ := Filter.nonempty_of_mem hm
  exact ht

private lemma tensorFilter_mem_or_compl (U : Ultrafilter ℕ) (V : ℕ → Ultrafilter ℕ)
    (S : Set (ℕ × ℕ)) : S ∈ tensorFilter U V ∨ Sᶜ ∈ tensorFilter U V := by
  rcases Ultrafilter.mem_or_compl_mem U
      {m : ℕ | {t : ℕ | (m, t) ∈ S} ∈ (V m : Filter ℕ)} with h | hc
  · exact Or.inl h
  · have hc' : {m : ℕ | {t : ℕ | (m, t) ∈ Sᶜ} ∈ (V m : Filter ℕ)} ∈ (U : Filter ℕ) :=
      Filter.mem_of_superset hc fun m hm =>
        (Ultrafilter.mem_or_compl_mem (V m) {t : ℕ | (m, t) ∈ S}).resolve_left hm
    exact Or.inr hc'

private lemma tensorFilter_not_both (U : Ultrafilter ℕ) (V : ℕ → Ultrafilter ℕ)
    (S : Set (ℕ × ℕ)) (hS : S ∈ tensorFilter U V) (hSc : Sᶜ ∈ tensorFilter U V) : False := by
  have := tensorFilter_neBot U V
  obtain ⟨_, h1, h2⟩ := Filter.nonempty_of_mem (Filter.inter_mem hS hSc)
  exact h2 h1

private noncomputable def tensorUF (U : Ultrafilter ℕ) (V : ℕ → Ultrafilter ℕ) :
    Ultrafilter (ℕ × ℕ) :=
  haveI := tensorFilter_neBot U V
  Ultrafilter.ofComplNotMemIff (tensorFilter U V) fun S =>
    ⟨fun hnc => (tensorFilter_mem_or_compl U V S).resolve_right hnc,
     tensorFilter_not_both U V S⟩

private lemma mem_tensorUF (U : Ultrafilter ℕ) (V : ℕ → Ultrafilter ℕ) (S : Set (ℕ × ℕ)) :
    S ∈ (tensorUF U V : Filter (ℕ × ℕ)) ↔
      {m : ℕ | {t : ℕ | (m, t) ∈ S} ∈ (V m : Filter ℕ)} ∈ (U : Filter ℕ) := Iff.rfl

private lemma univ_natCofinal : NatCofinal Set.univ :=
  fun N => ⟨N + 1, trivial, Nat.lt_succ_self N⟩

/-- Fixed free ultrafilter `baseUF` on `ℕ` and the first extension `modelA = ℕ^ℕ / baseUF`. -/
private noncomputable def baseUF : Ultrafilter ℕ :=
  Classical.choose (exists_free_ultrafilter_on univ_natCofinal)

private lemma baseUF_le_atTop : (baseUF : Filter ℕ) ≤ Filter.atTop :=
  (Classical.choose_spec (exists_free_ultrafilter_on univ_natCofinal)).2

private lemma baseUF_atTop_mem (m₀ : ℕ) : {m : ℕ | m₀ ≤ m} ∈ (baseUF : Filter ℕ) :=
  baseUF_le_atTop (Filter.mem_atTop m₀)

private noncomputable def modelA : Arithmetic.{0} := ultraArith ℕ baseUF

private noncomputable def embedA : ℕ → modelA.Carrier := ultraConst baseUF

private lemma isElementaryEnd_embedA : IsElementaryEnd natArith modelA embedA :=
  ultra_isElementaryEnd baseUF

private noncomputable def witnessSeq (m : ℕ) : ℕ :=
  Classical.choose (typeSet_nonempty m)

private lemma witnessSeq_mem (m : ℕ) : witnessSeq m ∈ typeSet m :=
  Classical.choose_spec (typeSet_nonempty m)

private lemma embedBA_wd (α β : Formula 2) (h : sclSetoid.r α β) :
    (ultraSetoid baseUF).r (fun m => fnOf α (witnessSeq m)) (fun m => fnOf β (witnessSeq m)) := by
  obtain ⟨m₀, hm₀⟩ := h
  exact Filter.mem_of_superset (baseUF_atTop_mem m₀) fun m hm =>
    hm₀ (witnessSeq m) (typeSet_anti hm (witnessSeq_mem m))

private noncomputable def embedBA : modelB.Carrier → modelA.Carrier :=
  Quotient.map (fun α m => fnOf α (witnessSeq m)) embedBA_wd

private lemma isElementary_embedBA : IsElementary modelB modelA embedBA := by
  intro k φ x
  have hrep : ∃ α : Fin k → Formula 2, x = fun l => mkB (α l) :=
    ⟨fun l => Quotient.out (x l), funext fun l => (Quotient.out_eq (x l)).symm⟩
  obtain ⟨α, rfl⟩ := hrep
  change φ.Realize modelB (fun l => mkB (α l)) ↔
    φ.Realize (ultraArith ℕ baseUF) (fun l => mkU baseUF fun m => fnOf (α l) (witnessSeq m))
  rw [modelB_realize, ultra_realize]
  constructor
  · rintro ⟨m₀, hm₀⟩
    exact Filter.mem_of_superset (baseUF_atTop_mem m₀) fun m hm =>
      hm₀ (witnessSeq m) (typeSet_anti hm (witnessSeq_mem m))
  · intro hU
    rcases inType_or_not_of_formula (pullF φ α) _ (pullF_realize φ α) with hφ | hnφ
    · exact hφ
    · obtain ⟨m₀, hm₀⟩ := hnφ
      have hnU : {m : ℕ | ¬ φ.Realize natArith (fun l => fnOf (α l) (witnessSeq m))} ∈
          (baseUF : Filter ℕ) :=
        Filter.mem_of_superset (baseUF_atTop_mem m₀) fun m hm =>
          hm₀ (witnessSeq m) (typeSet_anti hm (witnessSeq_mem m))
      obtain ⟨m, h1, h2⟩ := Filter.nonempty_of_mem (Filter.inter_mem hU hnU)
      exact absurd h1 h2

private lemma embedBA_comp : embedBA ∘ embedB = embedA := by
  funext n
  exact Quotient.sound (Filter.Eventually.of_forall fun m => fnOf_constFn n (witnessSeq m))

private lemma codedSets_B_subset_A :
    codedSets natArith modelB embedB ⊆ codedSets natArith modelA embedA :=
  codedSets_mono_of_isElementary isElementary_embedBA embedBA_comp

/-- General fiberwise tensor-ultrapower amalgam construction: any sequence of infinite subsets
`E m ⊆ typeSet m` yields a genuine amalgam of `modelA` and `modelB` over `natArith`
end-extending `modelA`, together with direct fiberwise transfer of `2`-variable formulas between
elements of `modelA` and the generator `genB` of `modelB`. -/
private lemma exists_fiber_amalgam (E : ℕ → Set ℕ)
    (hsub : ∀ m : ℕ, E m ⊆ typeSet m) (hinf : ∀ m : ℕ, NatCofinal (E m)) :
    ∃ (N : Arithmetic.{0}) (f : modelA.Carrier → N.Carrier) (g : modelB.Carrier → N.Carrier),
      IsAmalgam natArith modelA modelB N embedA embedB f g ∧
      ∀ (φ : Formula 2) (γ : ℕ → ℕ),
        (∃ m₀ : ℕ, ∀ m ≥ m₀, ∀ t ∈ E m, φ.Realize natArith ![γ m, t]) →
        φ.Realize N ![f (mkU baseUF γ), g genB] := by
  let V : ℕ → Ultrafilter ℕ := fun m => Classical.choose (exists_free_ultrafilter_on (hinf m))
  have hVE : ∀ m : ℕ, E m ∈ (V m : Filter ℕ) :=
    fun m => (Classical.choose_spec (exists_free_ultrafilter_on (hinf m))).1
  have hVtop : ∀ m : ℕ, (V m : Filter ℕ) ≤ Filter.atTop :=
    fun m => (Classical.choose_spec (exists_free_ultrafilter_on (hinf m))).2
  let W : Ultrafilter (ℕ × ℕ) := tensorUF baseUF V
  let Nhat : Arithmetic.{0} := ultraArith (ℕ × ℕ) W
  have hPA_Nhat : ModelsPA Nhat :=
    modelsPA_of_isElementary modelsPA_natArith (ultra_isElementaryEnd W).1
  let fhat : modelA.Carrier → Nhat.Carrier :=
    Quotient.map (fun (γ : ℕ → ℕ) (p : ℕ × ℕ) => γ p.1) fun γ₁ γ₂ h =>
      (mem_tensorUF baseUF V _).mpr
        (Filter.mem_of_superset h fun m (hm : γ₁ m = γ₂ m) =>
          Filter.mem_of_superset Filter.univ_mem fun _ _ => hm)
  have hfhat_end : IsElementaryEnd modelA Nhat fhat := by
    refine ⟨fun k φ x => ?_, fun x y hy => ?_⟩
    · obtain ⟨γ, rfl⟩ : ∃ γ : Fin k → ℕ → ℕ, x = fun l => mkU baseUF (γ l) :=
        ⟨fun l => Quotient.out (x l), funext fun l => (Quotient.out_eq (x l)).symm⟩
      change φ.Realize (ultraArith ℕ baseUF) (fun l => mkU baseUF (γ l)) ↔
        φ.Realize Nhat (fun l => mkU W fun p => γ l p.1)
      rw [ultra_realize, ultra_realize, mem_tensorUF]
      constructor
      · intro h
        exact Filter.mem_of_superset h fun m hm =>
          Filter.mem_of_superset Filter.univ_mem fun _ _ => hm
      · intro h
        refine Filter.mem_of_superset h fun m hm => ?_
        obtain ⟨_, ht⟩ := Filter.nonempty_of_mem hm
        exact ht
    · revert hy
      refine Quotient.inductionOn₂ x y fun γ h hlt => ?_
      change mkU W h < mkU W (fun p => γ p.1) at hlt
      rw [ultra_lt_iff, mem_tensorUF] at hlt
      let δ : ℕ → ℕ := fun m =>
        letI := Classical.dec ({t : ℕ | h (m, t) < γ m} ∈ (V m : Filter ℕ))
        if hm : {t : ℕ | h (m, t) < γ m} ∈ (V m : Filter ℕ) then
          Classical.choose (ultra_finite_choice (V m) hm)
        else 0
      refine ⟨mkU baseUF δ, Quotient.sound ((mem_tensorUF baseUF V _).mpr ?_)⟩
      refine Filter.mem_of_superset hlt
        fun m (hm : {t : ℕ | h (m, t) < γ m} ∈ (V m : Filter ℕ)) => ?_
      have hspec := (Classical.choose_spec (ultra_finite_choice (V m) hm)).2
      refine Filter.mem_of_superset hspec fun t (ht : h (m, t) = _) => ?_
      change δ m = h (m, t)
      simp only [δ, dif_pos hm]
      exact ht.symm
  have htypeW : ∀ m₀ : ℕ, {p : ℕ × ℕ | p.2 ∈ typeSet m₀} ∈ (W : Filter (ℕ × ℕ)) := fun m₀ =>
    (mem_tensorUF baseUF V _).mpr (Filter.mem_of_superset (baseUF_atTop_mem m₀) fun m hm =>
      Filter.mem_of_superset (hVE m) fun t ht => typeSet_anti hm (hsub m ht))
  let ghat : modelB.Carrier → Nhat.Carrier :=
    Quotient.map (fun (α : Formula 2) (p : ℕ × ℕ) => fnOf α p.2) fun α₁ α₂ h => by
      obtain ⟨m₀, hm₀⟩ := h
      exact Filter.mem_of_superset (htypeW m₀) fun p hp => hm₀ p.2 hp
  have hghat_elem : IsElementary modelB Nhat ghat := by
    intro k φ x
    obtain ⟨α, rfl⟩ : ∃ α : Fin k → Formula 2, x = fun l => mkB (α l) :=
      ⟨fun l => Quotient.out (x l), funext fun l => (Quotient.out_eq (x l)).symm⟩
    change φ.Realize modelB (fun l => mkB (α l)) ↔
      φ.Realize Nhat (fun l => mkU W fun p => fnOf (α l) p.2)
    rw [modelB_realize, ultra_realize]
    constructor
    · rintro ⟨m₀, hm₀⟩
      exact Filter.mem_of_superset (htypeW m₀) fun p hp => hm₀ p.2 hp
    · intro hW
      rcases inType_or_not_of_formula (pullF φ α) _ (pullF_realize φ α) with hφ | hnφ
      · exact hφ
      · obtain ⟨m₀, hm₀⟩ := hnφ
        have hnW : {p : ℕ × ℕ | ¬ φ.Realize natArith (fun l => fnOf (α l) p.2)} ∈
            (W : Filter (ℕ × ℕ)) :=
          Filter.mem_of_superset (htypeW m₀) fun p hp => hm₀ p.2 hp
        obtain ⟨p, h1, h2⟩ := Filter.nonempty_of_mem (Filter.inter_mem hW hnW)
        exact absurd h1 h2
  have hcomm : fhat ∘ embedA = ghat ∘ embedB := by
    funext n
    exact Quotient.sound (Filter.Eventually.of_forall fun p => (fnOf_constFn n p.2).symm)
  have hinter : Set.range fhat ∩ Set.range ghat = Set.range (fhat ∘ embedA) := by
    refine Set.Subset.antisymm ?_ ?_
    · rintro _ ⟨⟨x, rfl⟩, ⟨y, hxy⟩⟩
      revert hxy
      refine Quotient.inductionOn₂ x y fun γ α (heq : ghat (mkB α) = fhat (mkU baseUF γ)) => ?_
      obtain ⟨m₀, ⟨n, hn⟩ | ⟨H, hH⟩⟩ := typeForm_canon α
      · have hy : mkB α = embedB n :=
          Quotient.sound ⟨m₀, fun t ht => (hn t ht).trans (fnOf_constFn n t).symm⟩
        exact ⟨n, ((congr_fun hcomm n).trans (congrArg ghat hy.symm)).trans heq⟩
      · exfalso
        have heqW : {p : ℕ × ℕ | fnOf α p.2 = γ p.1} ∈ (W : Filter (ℕ × ℕ)) :=
          Quotient.exact heq
        have hneW : {p : ℕ × ℕ | fnOf α p.2 ≠ γ p.1} ∈ (W : Filter (ℕ × ℕ)) := by
          rw [mem_tensorUF]
          refine Filter.mem_of_superset (baseUF_atTop_mem m₀) fun m hm => ?_
          have hgt : {t : ℕ | H (γ m + 1) < t} ∈ (V m : Filter ℕ) :=
            hVtop m (Filter.eventually_gt_atTop (H (γ m + 1)))
          refine Filter.mem_of_superset (Filter.inter_mem (hVE m) hgt) fun t ⟨htE, htH⟩ => ?_
          have hge : γ m + 1 ≤ fnOf α t := hH (γ m + 1) t (typeSet_anti hm (hsub m htE)) htH
          exact Nat.ne_of_gt (Nat.lt_of_succ_le hge)
        obtain ⟨p, h1, h2⟩ := Filter.nonempty_of_mem (Filter.inter_mem heqW hneW)
        exact h2 h1
    · rintro _ ⟨n, rfl⟩
      exact ⟨⟨embedA n, rfl⟩, ⟨embedB n, (congr_fun hcomm n).symm⟩⟩
  -- Restrict `Nhat` to its definable closure over `range fhat ∪ range ghat`.
  let S : Set Nhat.Carrier := Set.range fhat ∪ Set.range ghat
  let N : Arithmetic.{0} := dclArith Nhat S
  have hsub_elem : IsElementary N Nhat Subtype.val := dcl_isElementary hPA_Nhat S
  let f : modelA.Carrier → N.Carrier :=
    fun a => ⟨fhat a, isSingletonDef_mem (Or.inl ⟨a, rfl⟩)⟩
  let g : modelB.Carrier → N.Carrier :=
    fun b => ⟨ghat b, isSingletonDef_mem (Or.inr ⟨b, rfl⟩)⟩
  have hf_elem : IsElementary modelA N f := fun k φ a =>
    (hfhat_end.1 k φ a).trans (hsub_elem k φ (f ∘ a)).symm
  have hg_elem : IsElementary modelB N g := fun k φ b =>
    (hghat_elem k φ b).trans (hsub_elem k φ (g ∘ b)).symm
  have hf_end : IsElementaryEnd modelA N f := by
    refine ⟨hf_elem, fun a y hy => ?_⟩
    obtain ⟨a', ha'⟩ := hfhat_end.2 a y.1 hy
    exact ⟨a', Subtype.ext ha'⟩
  have hcommN : f ∘ embedA = g ∘ embedB := by
    funext n
    exact Subtype.ext (congr_fun hcomm n)
  have hinterN : Set.range f ∩ Set.range g = Set.range (f ∘ embedA) := by
    ext y
    constructor
    · rintro ⟨⟨a, rfl⟩, ⟨b, hab⟩⟩
      have hmem : fhat a ∈ Set.range fhat ∩ Set.range ghat :=
        ⟨⟨a, rfl⟩, ⟨b, congrArg Subtype.val hab⟩⟩
      rw [hinter] at hmem
      obtain ⟨n, hn⟩ := hmem
      exact ⟨n, Subtype.ext hn⟩
    · rintro ⟨n, rfl⟩
      exact ⟨⟨embedA n, rfl⟩, ⟨embedB n, (congr_fun hcommN n).symm⟩⟩
  have hS_eq : {y : N.Carrier | y.1 ∈ S} = Set.range f ∪ Set.range g := by
    ext y
    constructor
    · rintro (⟨a, ha⟩ | ⟨b, hb⟩)
      · exact Or.inl ⟨a, Subtype.ext ha⟩
      · exact Or.inr ⟨b, Subtype.ext hb⟩
    · rintro (⟨a, rfl⟩ | ⟨b, rfl⟩)
      · exact Or.inl ⟨a, rfl⟩
      · exact Or.inr ⟨b, rfl⟩
  have hgen : ∀ y : N.Carrier, DefinableOver N (Set.range f ∪ Set.range g) {y} :=
    fun y => hS_eq ▸ dcl_definableOver_self hPA_Nhat S y
  refine ⟨N, f, g, ⟨hf_end, hg_elem, hcommN, hinterN, hgen⟩, fun φ γ hφ => ?_⟩
  obtain ⟨m₀, hm₀⟩ := hφ
  refine (hsub_elem 2 φ ![f (mkU baseUF γ), g genB]).mpr ?_
  have hpair : (Subtype.val ∘ ![f (mkU baseUF γ), g genB]) =
      fun l => mkU W (![fun p : ℕ × ℕ => γ p.1, fun p : ℕ × ℕ => fnOf idFn p.2] l) := by
    funext l
    refine Fin.cases rfl (fun j => ?_) l
    exact Fin.cases rfl (fun k => k.elim0) j
  rw [hpair, ultra_realize, mem_tensorUF]
  refine Filter.mem_of_superset (baseUF_atTop_mem m₀) fun m hm =>
    Filter.mem_of_superset (hVE m) fun t ht => ?_
  change φ.Realize natArith
    (fun l : Fin 2 => (![fun p : ℕ × ℕ => γ p.1, fun p : ℕ × ℕ => fnOf idFn p.2] l) (m, t))
  have harg : (fun l : Fin 2 =>
      (![fun p : ℕ × ℕ => γ p.1, fun p : ℕ × ℕ => fnOf idFn p.2] l) (m, t)) = ![γ m, t] :=
    funext fun l => Fin.cases rfl (fun j => Fin.cases (fnOf_idFn t) (fun k => k.elim0) j) l
  rw [harg]
  exact hm₀ m hm t ht

/-- Finite binary prefix `(ξ 0, ..., ξ (k - 1))` of an infinite branch `ξ : ℕ → Bool`. -/
private def branchPref (ξ : ℕ → Bool) (k : ℕ) : List Bool :=
  (List.range k).map ξ

private lemma branchPref_length (ξ : ℕ → Bool) (k : ℕ) : (branchPref ξ k).length = k := by
  simp [branchPref]

private lemma branchPref_prefix (ξ : ℕ → Bool) {k m : ℕ} (h : k ≤ m) :
    branchPref ξ k <+: branchPref ξ m := by
  have hr : List.range k <+: List.range m := by
    rw [List.prefix_iff_eq_take]
    simp [h]
  exact hr.map ξ

private lemma branchPref_not_prefix {ξ η : ℕ → Bool} {k m : ℕ} (hkm : k + 1 ≤ m)
    (hne : ξ k ≠ η k) : ¬ (branchPref ξ (k + 1) <+: branchPref η m) := by
  intro hp
  have h1 : k < (branchPref ξ (k + 1)).length := by simp [branchPref]
  have h2 : k < (branchPref η m).length := by simp [branchPref]; omega
  have heq := List.IsPrefix.getElem hp h1
  simp only [branchPref, List.getElem_map, List.getElem_range] at heq
  exact hne heq

private def branchFiber (ξ : ℕ → Bool) (m : ℕ) : Set ℕ :=
  {t : ℕ | t ∈ typeSet m ∧ TreeLt (treeWalk (rootSeq m) (branchPref ξ m)) t}

private lemma branchFiber_subset (ξ : ℕ → Bool) (m : ℕ) : branchFiber ξ m ⊆ typeSet m :=
  fun _ h => h.1

private lemma branchFiber_infinite (ξ : ℕ → Bool) (m : ℕ) : NatCofinal (branchFiber ξ m) :=
  coneDense_infinite_above (stageSeq_inv m) (treeLe_treeWalk (rootSeq m) (branchPref ξ m))

private noncomputable def nodeElem (w : List Bool) : modelA.Carrier :=
  mkU baseUF fun m => treeWalk (rootSeq m) w

/-- Continuum-many (`ℕ → Bool`) pairwise non-isomorphic amalgams of `modelA` and `modelB` over
`natArith` in universe `0`. -/
private lemma exists_continuum_amalgams_zero :
    ∃ (N : (ℕ → Bool) → Arithmetic.{0})
      (f : ∀ ξ, modelA.Carrier → (N ξ).Carrier)
      (g : ∀ ξ, modelB.Carrier → (N ξ).Carrier),
      (∀ ξ, IsAmalgam natArith modelA modelB (N ξ) embedA embedB (f ξ) (g ξ)) ∧
      (∀ (ξ : ℕ → Bool) (k : ℕ),
        treeLtF.Realize (N ξ) ![f ξ (nodeElem (branchPref ξ (k + 1))), g ξ genB]) ∧
      (∀ (ξ η : ℕ → Bool) (k : ℕ), ξ k ≠ η k →
        ¬ treeLtF.Realize (N η) ![f η (nodeElem (branchPref ξ (k + 1))), g η genB]) ∧
      (∀ ξ η : ℕ → Bool, ξ ≠ η →
        ¬ ∃ e : (N ξ).Carrier ≃ (N η).Carrier,
          IsElementary (N ξ) (N η) e ∧
          (∀ a, e (f ξ a) = f η a) ∧ ∀ b, e (g ξ b) = g η b) := by
  have hex := fun ξ => exists_fiber_amalgam (branchFiber ξ)
    (branchFiber_subset ξ) (branchFiber_infinite ξ)
  let N : (ℕ → Bool) → Arithmetic.{0} := fun ξ => Classical.choose (hex ξ)
  let f : ∀ ξ, modelA.Carrier → (N ξ).Carrier :=
    fun ξ => Classical.choose (Classical.choose_spec (hex ξ))
  let g : ∀ ξ, modelB.Carrier → (N ξ).Carrier :=
    fun ξ => Classical.choose (Classical.choose_spec (Classical.choose_spec (hex ξ)))
  have hspec : ∀ ξ, IsAmalgam natArith modelA modelB (N ξ) embedA embedB (f ξ) (g ξ) ∧
      ∀ (φ : Formula 2) (γ : ℕ → ℕ),
        (∃ m₀ : ℕ, ∀ m ≥ m₀, ∀ t ∈ branchFiber ξ m, φ.Realize natArith ![γ m, t]) →
        φ.Realize (N ξ) ![f ξ (mkU baseUF γ), g ξ genB] :=
    fun ξ => Classical.choose_spec (Classical.choose_spec (Classical.choose_spec (hex ξ)))
  have hpos : ∀ (ξ : ℕ → Bool) (k : ℕ),
      treeLtF.Realize (N ξ) ![f ξ (nodeElem (branchPref ξ (k + 1))), g ξ genB] := by
    intro ξ k
    refine (hspec ξ).2 treeLtF (fun m => treeWalk (rootSeq m) (branchPref ξ (k + 1)))
      ⟨k + 1, fun m hm t ht => (treeLtF_realize_nat _ _).mpr ?_⟩
    exact treeLe_treeLt_trans
      (treeLe_treeWalk_of_prefix (branchPref_prefix ξ hm) (rootSeq m)) ht.2
  have hneg : ∀ (ξ η : ℕ → Bool) (k : ℕ), ξ k ≠ η k →
      ¬ treeLtF.Realize (N η) ![f η (nodeElem (branchPref ξ (k + 1))), g η genB] := by
    intro ξ η k hne
    change (fNot treeLtF).Realize (N η) ![f η (nodeElem (branchPref ξ (k + 1))), g η genB]
    refine (hspec η).2 (fNot treeLtF) (fun m => treeWalk (rootSeq m) (branchPref ξ (k + 1)))
      ⟨k + 1, fun m hm t ht => ?_⟩
    rw [fNot_realize, treeLtF_realize_nat]
    intro hlt
    refine treeWalk_incomparable (rootSeq m) (branchPref ξ (k + 1)) (branchPref η m)
      (by simp [branchPref_length, hm]) (branchPref_not_prefix hm hne)
      t (Or.inr hlt) (Or.inr ht.2)
  refine ⟨N, f, g, fun ξ => (hspec ξ).1, hpos, hneg, fun ξ η hne ⟨e, he, hf, hg⟩ => ?_⟩
  have hexk : ∃ k : ℕ, ξ k ≠ η k := by
    by_contra hall
    push Not at hall
    exact hne (funext hall)
  obtain ⟨k, hk⟩ := hexk
  let a := nodeElem (branchPref ξ (k + 1))
  have h1 := (he 2 treeLtF ![f ξ a, g ξ genB]).mp (hpos ξ k)
  have hcomp : e ∘ ![f ξ a, g ξ genB] = ![f η a, g η genB] := by
    funext i
    refine Fin.cases (hf a) (fun j => ?_) i
    exact Fin.cases (hg genB) (fun l => l.elim0) j
  rw [hcomp] at h1
  exact hneg ξ η k hk h1

end UltrapowerAmalgams

/-! ### Section 8: Universe lifting `Arithmetic.{0} → Arithmetic.{u}` and main refutation -/

section UniverseLift

private abbrev uliftCommSemiring (M : Arithmetic.{0}) : CommSemiring (ULift.{u} M.Carrier) where
  zero := ULift.up 0
  one := ULift.up 1
  add x y := ULift.up (x.down + y.down)
  mul x y := ULift.up (x.down * y.down)
  add_assoc x y z := congrArg ULift.up (add_assoc x.down y.down z.down)
  zero_add x := congrArg ULift.up (zero_add x.down)
  add_zero x := congrArg ULift.up (add_zero x.down)
  nsmul k x := ULift.up (k • x.down)
  nsmul_zero x := congrArg ULift.up (zero_nsmul x.down)
  nsmul_succ k x := congrArg ULift.up (succ_nsmul x.down k)
  add_comm x y := congrArg ULift.up (add_comm x.down y.down)
  left_distrib x y z := congrArg ULift.up (left_distrib x.down y.down z.down)
  right_distrib x y z := congrArg ULift.up (right_distrib x.down y.down z.down)
  zero_mul x := congrArg ULift.up (zero_mul x.down)
  mul_zero x := congrArg ULift.up (mul_zero x.down)
  mul_assoc x y z := congrArg ULift.up (mul_assoc x.down y.down z.down)
  one_mul x := congrArg ULift.up (one_mul x.down)
  mul_one x := congrArg ULift.up (mul_one x.down)
  npow k x := ULift.up (x.down ^ k)
  npow_zero x := congrArg ULift.up (pow_zero x.down)
  npow_succ k x := congrArg ULift.up (pow_succ x.down k)
  mul_comm x y := congrArg ULift.up (mul_comm x.down y.down)

private noncomputable abbrev uliftLinearOrder (M : Arithmetic.{0}) :
    LinearOrder (ULift.{u} M.Carrier) :=
  letI := Classical.decRel (fun x y : M.Carrier => x ≤ y)
  letI := Classical.decRel (fun x y : M.Carrier => x < y)
  letI := Classical.typeDecidableEq M.Carrier
  LinearOrder.lift' (ULift.down : ULift.{u} M.Carrier → M.Carrier) Equiv.ulift.injective

private noncomputable abbrev liftArith (M : Arithmetic.{0}) : Arithmetic.{u} where
  Carrier := ULift.{u} M.Carrier
  semiring := uliftCommSemiring M
  order := uliftLinearOrder M

private def liftMap {M N : Arithmetic.{0}} (e : M.Carrier → N.Carrier) :
    (liftArith.{u} M).Carrier → (liftArith.{u} N).Carrier :=
  fun x => ULift.up (e x.down)

private lemma liftArith_term_eval (M : Arithmetic.{0}) {n : ℕ}
    (a : Fin n → (liftArith.{u} M).Carrier) :
    ∀ s : Term n, (s.eval (liftArith.{u} M) a).down = s.eval M (ULift.down ∘ a)
  | .var _ => rfl
  | .zero => rfl
  | .one => rfl
  | .add s t => congrArg₂ (· + ·) (liftArith_term_eval M a s) (liftArith_term_eval M a t)
  | .mul s t => congrArg₂ (· * ·) (liftArith_term_eval M a s) (liftArith_term_eval M a t)

private lemma liftArith_realize (M : Arithmetic.{0}) :
    ∀ {n : ℕ} (φ : Formula n) (a : Fin n → (liftArith.{u} M).Carrier),
      φ.Realize (liftArith.{u} M) a ↔ φ.Realize M (ULift.down ∘ a)
  | _, .falsum, _ => Iff.rfl
  | _, .equal s t, a => by
    simp only [Formula.Realize, ← liftArith_term_eval]
    exact Equiv.ulift.injective.eq_iff.symm
  | _, .less s t, a => by
    simp only [Formula.Realize, ← liftArith_term_eval]
    exact Iff.rfl
  | _, .imp φ ψ, a => by
    simp [Formula.Realize, liftArith_realize M φ a, liftArith_realize M ψ a]
  | _, .all φ, a => by
    simp only [Formula.Realize]
    refine ⟨fun h x => ?_, fun h x => ?_⟩
    · have hx := (liftArith_realize M φ (Fin.snoc a (ULift.up x))).mp (h (ULift.up x))
      have hsnoc : ULift.down ∘ Fin.snoc a (ULift.up x) = Fin.snoc (ULift.down ∘ a) x := by
        funext i
        exact Fin.lastCases (by simp) (fun j => by simp) i
      rwa [hsnoc] at hx
    · refine (liftArith_realize M φ (Fin.snoc a x)).mpr ?_
      have hsnoc : ULift.down ∘ Fin.snoc a x = Fin.snoc (ULift.down ∘ a) x.down := by
        funext i
        exact Fin.lastCases (by simp) (fun j => by simp) i
      rw [hsnoc]
      exact h x.down

private lemma liftArith_modelsPA {M : Arithmetic.{0}} (hM : ModelsPA M) :
    ModelsPA (liftArith.{u} M) :=
  modelsPA_of_elem_equiv hM fun φ => by
    rw [liftArith_realize]
    have h : ULift.down ∘ (![] : Fin 0 → (liftArith.{u} M).Carrier) = ![] := by
      funext i
      exact i.elim0
    rw [h]

private lemma liftArith_isElementary {M N : Arithmetic.{0}} {e : M.Carrier → N.Carrier}
    (he : IsElementary M N e) :
    IsElementary (liftArith.{u} M) (liftArith.{u} N) (liftMap.{u} e) := by
  intro n φ a
  rw [liftArith_realize, liftArith_realize]
  exact he n φ (ULift.down ∘ a)

private lemma liftArith_isElementaryEnd {M N : Arithmetic.{0}} {e : M.Carrier → N.Carrier}
    (he : IsElementaryEnd M N e) :
    IsElementaryEnd (liftArith.{u} M) (liftArith.{u} N) (liftMap.{u} e) := by
  refine ⟨liftArith_isElementary he.1, fun x y hy => ?_⟩
  obtain ⟨m, hm⟩ := he.2 x.down y.down hy
  exact ⟨ULift.up m, congrArg ULift.up hm⟩

private lemma liftArith_definableOver {M : Arithmetic.{0}} {S P : Set M.Carrier} :
    DefinableOver (liftArith.{u} M) (ULift.down ⁻¹' S) (ULift.down ⁻¹' P) ↔
      DefinableOver M S P := by
  constructor
  · rintro ⟨n, φ, a, ha, hφ⟩
    refine ⟨n, φ, ULift.down ∘ a, fun i => ha i, fun x => ?_⟩
    have hx := (hφ (ULift.up x)).trans (liftArith_realize M φ (Fin.snoc a (ULift.up x)))
    have hsnoc : ULift.down ∘ Fin.snoc a (ULift.up x) = Fin.snoc (ULift.down ∘ a) x :=
      funext (Fin.lastCases
        ((congrArg ULift.down
          (@Fin.snoc_last n (fun _ => ULift.{u} M.Carrier) (ULift.up x) a)).trans
          (@Fin.snoc_last n (fun _ => M.Carrier) x (ULift.down ∘ a)).symm)
        (fun j =>
          (congrArg ULift.down
            (@Fin.snoc_castSucc n (fun _ => ULift.{u} M.Carrier) (ULift.up x) a j)).trans
            (@Fin.snoc_castSucc n (fun _ => M.Carrier) x (ULift.down ∘ a) j).symm))
    exact hx.trans (iff_of_eq (congrArg (φ.Realize M) hsnoc))
  · rintro ⟨n, φ, a, ha, hφ⟩
    let a' : Fin n → (liftArith.{u} M).Carrier := fun i => ULift.up (a i)
    refine ⟨n, φ, a', fun i => ha i, fun x => ?_⟩
    have hsnoc : ULift.down ∘ Fin.snoc a' x = Fin.snoc a x.down :=
      funext (Fin.lastCases
        ((congrArg ULift.down (@Fin.snoc_last n (fun _ => ULift.{u} M.Carrier) x a')).trans
          (@Fin.snoc_last n (fun _ => M.Carrier) x.down a).symm)
        (fun j =>
          (congrArg ULift.down (@Fin.snoc_castSucc n (fun _ => ULift.{u} M.Carrier) x a' j)).trans
            (@Fin.snoc_castSucc n (fun _ => M.Carrier) x.down a j).symm))
    exact (hφ x.down).trans ((iff_of_eq (congrArg (φ.Realize M) hsnoc.symm)).trans
      (liftArith_realize M φ (Fin.snoc a' x)).symm)

private lemma liftArith_codedSets {M N : Arithmetic.{0}} {e : M.Carrier → N.Carrier}
    {P : Set (liftArith.{u} M).Carrier} :
    P ∈ codedSets (liftArith.{u} M) (liftArith.{u} N) (liftMap.{u} e) ↔
      ULift.up ⁻¹' P ∈ codedSets M N e := by
  constructor
  · rintro ⟨Q, hQ, rfl⟩
    have hpre : (ULift.down ⁻¹' (ULift.up ⁻¹' Q) : Set (liftArith.{u} N).Carrier) = Q := rfl
    have hQ' : DefinableOver N Set.univ (ULift.up ⁻¹' Q) :=
      liftArith_definableOver.mp (hpre.symm ▸ hQ)
    exact ⟨ULift.up ⁻¹' Q, hQ', rfl⟩
  · rintro ⟨Q, hQ, hP⟩
    have hQ' : DefinableOver (liftArith.{u} N) Set.univ (ULift.down ⁻¹' Q) :=
      liftArith_definableOver.mpr hQ
    refine ⟨ULift.down ⁻¹' Q, hQ', ?_⟩
    ext x
    exact Set.ext_iff.mp hP x.down

private lemma liftArith_codedSets_subset {M A B : Arithmetic.{0}}
    {i : M.Carrier → A.Carrier} {j : M.Carrier → B.Carrier}
    (h : codedSets M B j ⊆ codedSets M A i) :
    codedSets (liftArith.{u} M) (liftArith.{u} B) (liftMap.{u} j) ⊆
      codedSets (liftArith.{u} M) (liftArith.{u} A) (liftMap.{u} i) :=
  fun _ hP => liftArith_codedSets.mpr (h (liftArith_codedSets.mp hP))

private lemma liftArith_isAmalgam {M A B N : Arithmetic.{0}}
    {i : M.Carrier → A.Carrier} {j : M.Carrier → B.Carrier}
    {f : A.Carrier → N.Carrier} {g : B.Carrier → N.Carrier}
    (h : IsAmalgam M A B N i j f g) :
    IsAmalgam (liftArith.{u} M) (liftArith.{u} A) (liftArith.{u} B)
      (liftArith.{u} N) (liftMap.{u} i) (liftMap.{u} j) (liftMap.{u} f) (liftMap.{u} g) := by
  obtain ⟨hf, hg, hcomm, hinter, hgen⟩ := h
  refine ⟨liftArith_isElementaryEnd hf, liftArith_isElementary hg, ?_, ?_, ?_⟩
  · funext x
    exact congrArg ULift.up (congr_fun hcomm x.down)
  · ext y
    constructor
    · rintro ⟨⟨a, rfl⟩, ⟨b, hab⟩⟩
      have hmem : f a.down ∈ Set.range f ∩ Set.range g :=
        ⟨⟨a.down, rfl⟩, ⟨b.down, congrArg ULift.down hab⟩⟩
      rw [hinter] at hmem
      obtain ⟨m, hm⟩ := hmem
      exact ⟨ULift.up m, congrArg ULift.up hm⟩
    · rintro ⟨m, rfl⟩
      exact ⟨⟨liftMap.{u} i m, rfl⟩,
        ⟨liftMap.{u} j m, congrArg ULift.up (congr_fun hcomm m.down).symm⟩⟩
  · intro y
    have hS : ULift.down ⁻¹' (Set.range f ∪ Set.range g) =
        Set.range (liftMap.{u} f) ∪ Set.range (liftMap.{u} g) := by
      ext z
      constructor
      · rintro (⟨a, ha⟩ | ⟨b, hb⟩)
        · exact Or.inl ⟨ULift.up a, congrArg ULift.up ha⟩
        · exact Or.inr ⟨ULift.up b, congrArg ULift.up hb⟩
      · rintro (⟨a, rfl⟩ | ⟨b, rfl⟩)
        · exact Or.inl ⟨a.down, rfl⟩
        · exact Or.inr ⟨b.down, rfl⟩
    have hsing : (ULift.down ⁻¹' ({y.down} : Set N.Carrier) : Set (liftArith.{u} N).Carrier) =
        {y} := by
      ext z
      exact Equiv.ulift.injective.eq_iff
    rw [← hS, ← hsing]
    exact liftArith_definableOver.mpr (hgen y.down)

end UniverseLift

/-- Refutation of MathOverflow Question 335792 across all universes `u`: elementary end extensions
`i : M → A` and `j : M → B` of a model of Peano arithmetic satisfying
`codedSets M B j ⊆ codedSets M A i` need not admit a unique amalgam end-extending `A`. -/
theorem mathoverflow_335792_disproof : ¬ (∀ (M A B : Arithmetic.{u}) (i : M.Carrier → A.Carrier)
    (j : M.Carrier → B.Carrier), ModelsPA M →
    IsElementaryEnd M A i → IsElementaryEnd M B j → codedSets M B j ⊆ codedSets M A i →
    ∃ (N : Arithmetic.{u}) (f : A.Carrier → N.Carrier) (g : B.Carrier → N.Carrier),
      IsAmalgam M A B N i j f g ∧
      ∀ (N' : Arithmetic.{u}) (f' : A.Carrier → N'.Carrier) (g' : B.Carrier → N'.Carrier),
        IsAmalgam M A B N' i j f' g' →
        ∃ e : N.Carrier ≃ N'.Carrier,
          IsElementary N N' e ∧ (∀ a, e (f a) = f' a) ∧ ∀ b, e (g b) = g' b) := by
  intro hmain
  obtain ⟨Nf, ff, gf, ham, -, -, hnoniso⟩ := exists_continuum_amalgams_zero
  let ξ₀ : ℕ → Bool := fun _ => false
  let ξ₁ : ℕ → Bool := fun _ => true
  have hne : ξ₀ ≠ ξ₁ := fun h => Bool.false_ne_true (congr_fun h 0)
  obtain ⟨N, f, g, -, huniq⟩ := hmain
    (liftArith.{u} natArith) (liftArith.{u} modelA) (liftArith.{u} modelB)
    (liftMap.{u} embedA) (liftMap.{u} embedB)
    (liftArith_modelsPA modelsPA_natArith)
    (liftArith_isElementaryEnd isElementaryEnd_embedA)
    (liftArith_isElementaryEnd isElementaryEnd_embedB)
    (liftArith_codedSets_subset codedSets_B_subset_A)
  obtain ⟨e₀, he₀, hf₀, hg₀⟩ := huniq
    (liftArith.{u} (Nf ξ₀)) (liftMap.{u} (ff ξ₀)) (liftMap.{u} (gf ξ₀))
    (liftArith_isAmalgam (ham ξ₀))
  obtain ⟨e₁, he₁, hf₁, hg₁⟩ := huniq
    (liftArith.{u} (Nf ξ₁)) (liftMap.{u} (ff ξ₁)) (liftMap.{u} (gf ξ₁))
    (liftArith_isAmalgam (ham ξ₁))
  let e : (Nf ξ₀).Carrier ≃ (Nf ξ₁).Carrier :=
    Equiv.ulift.symm.trans ((e₀.symm.trans e₁).trans Equiv.ulift)
  refine hnoniso ξ₀ ξ₁ hne ⟨e, fun k φ a => ?_, fun a => ?_, fun b => ?_⟩
  · have h₀ := he₀ k φ (fun l => e₀.symm (ULift.up (a l)))
    have h₁ := he₁ k φ (fun l => e₀.symm (ULift.up (a l)))
    have hc₀ : e₀ ∘ (fun l => e₀.symm (ULift.up (a l))) = fun l => ULift.up (a l) := by
      funext l
      exact e₀.apply_symm_apply _
    have h₀' : φ.Realize N (fun l => e₀.symm (ULift.up (a l))) ↔ φ.Realize (Nf ξ₀) a :=
      h₀.trans ((iff_of_eq (congrArg (φ.Realize (liftArith.{u} (Nf ξ₀))) hc₀)).trans
        (liftArith_realize (Nf ξ₀) φ (fun l => ULift.up (a l))))
    have h₁' : φ.Realize N (fun l => e₀.symm (ULift.up (a l))) ↔ φ.Realize (Nf ξ₁) (e ∘ a) :=
      h₁.trans (liftArith_realize (Nf ξ₁) φ (e₁ ∘ fun l => e₀.symm (ULift.up (a l))))
    exact h₀'.symm.trans h₁'
  · change (e₁ (e₀.symm (liftMap.{u} (ff ξ₀) (ULift.up a)))).down = ff ξ₁ a
    rw [← hf₀ (ULift.up a), e₀.symm_apply_apply, hf₁ (ULift.up a)]
    rfl
  · change (e₁ (e₀.symm (liftMap.{u} (gf ξ₀) (ULift.up b)))).down = gf ξ₁ b
    rw [← hg₀ (ULift.up b), e₀.symm_apply_apply, hg₁ (ULift.up b)]
    rfl

end Mathoverflow335792

theorem OMA.disproof : ¬ OMA.S_mo_335792.main :=
  Mathoverflow335792.mathoverflow_335792_disproof
