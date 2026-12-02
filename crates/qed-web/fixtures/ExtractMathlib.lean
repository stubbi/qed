-- Extracts the Mathlib theorems the seed tool uses as development fixtures: names, signatures,
-- docstrings, modules, lines, axioms and constants used, as Lean itself reports them.
-- Run from a Lake project pinned to Mathlib 0df444a3 (Lean v4.33.1):
--   lake env lean ExtractMathlib.lean > mathlib-theorems.json

import Mathlib.Data.Nat.Prime.Basic
import Mathlib.Data.Nat.Prime.Infinite
import Mathlib.NumberTheory.LegendreSymbol.QuadraticReciprocity
import Mathlib.NumberTheory.Wilson
import Mathlib.FieldTheory.Finite.Basic
import Mathlib.NumberTheory.FLT.Four
import Mathlib.NumberTheory.SumFourSquares
import Mathlib.NumberTheory.Bertrand
import Mathlib.NumberTheory.Real.Irrational
import Mathlib.NumberTheory.ZetaValues
import Mathlib.Analysis.Real.Pi.Bounds
import Mathlib.Analysis.Real.Pi.Irrational
import Mathlib.Analysis.SpecificLimits.Basic
import Mathlib.Analysis.Calculus.MeanValue
import Mathlib.Topology.Order.IntermediateValue
import Mathlib.Analysis.InnerProductSpace.Basic
import Mathlib.Analysis.Complex.Polynomial.Basic
import Mathlib.Analysis.Complex.Liouville
import Mathlib.Analysis.SpecialFunctions.Exp
import Mathlib.Combinatorics.Pigeonhole
import Mathlib.Combinatorics.SimpleGraph.DegreeSum
import Mathlib.Combinatorics.Hall.Basic
import Mathlib.Combinatorics.SetFamily.LYM
import Mathlib.LinearAlgebra.Matrix.Determinant.Basic
import Mathlib.LinearAlgebra.Matrix.Charpoly.Coeff
import Mathlib.GroupTheory.Sylow
import Mathlib.GroupTheory.OrderOfElement
import Mathlib.GroupTheory.Coset.Card
import Mathlib.SetTheory.Cardinal.Basic
import Mathlib.SetTheory.Cardinal.SchroederBernstein
import Mathlib.Logic.Function.Basic
import Mathlib.Order.FixedPoints
import Mathlib.Order.Zorn
import Mathlib.Topology.Compactness.Compact
import Mathlib.Topology.Connected.Basic
import Mathlib.MeasureTheory.Measure.MeasureSpace
import Mathlib.MeasureTheory.Integral.IntervalIntegral.FundThmCalculus
import Mathlib.Probability.Independence.Basic
import Mathlib.Probability.StrongLaw
import Mathlib.CategoryTheory.Yoneda
import Mathlib.Computability.Halting
import Mathlib.InformationTheory.Hamming
import Mathlib.Dynamics.FixedPoints.Basic
import Mathlib.Geometry.Euclidean.Triangle
import Mathlib.Data.Nat.Fib.Basic
import Mathlib.Algebra.BigOperators.Intervals
import Mathlib.Algebra.Ring.GeomSum
import Mathlib.Analysis.PSeries
import Mathlib.NumberTheory.Padics.PadicNorm
import Mathlib.Analysis.MeanInequalities
import Mathlib.NumberTheory.PythagoreanTriples
import Mathlib.Combinatorics.Additive.ErdosGinzburgZiv
import Mathlib.Analysis.SpecialFunctions.Stirling
import Mathlib.Data.Fintype.Card
import Mathlib.ModelTheory.Satisfiability
import Mathlib.Logic.Godel.GodelBetaFunction
import Mathlib.Analysis.Convex.Jensen
import Mathlib.NumberTheory.Transcendental.Liouville.LiouvilleNumber
import Mathlib.RingTheory.Polynomial.Basic
import Lean
open Lean Meta Elab Command

def wantedMods : List Name := [`Mathlib.Data.Nat.Prime.Basic, `Mathlib.Data.Nat.Prime.Infinite, `Mathlib.NumberTheory.LegendreSymbol.QuadraticReciprocity, `Mathlib.NumberTheory.Wilson, `Mathlib.FieldTheory.Finite.Basic, `Mathlib.NumberTheory.FLT.Four, `Mathlib.NumberTheory.SumFourSquares, `Mathlib.NumberTheory.Bertrand, `Mathlib.NumberTheory.Real.Irrational, `Mathlib.NumberTheory.ZetaValues, `Mathlib.Analysis.Real.Pi.Bounds, `Mathlib.Analysis.Real.Pi.Irrational, `Mathlib.Analysis.SpecificLimits.Basic, `Mathlib.Analysis.Calculus.MeanValue, `Mathlib.Topology.Order.IntermediateValue, `Mathlib.Analysis.InnerProductSpace.Basic, `Mathlib.Analysis.Complex.Polynomial.Basic, `Mathlib.Analysis.Complex.Liouville, `Mathlib.Analysis.SpecialFunctions.Exp, `Mathlib.Combinatorics.Pigeonhole, `Mathlib.Combinatorics.SimpleGraph.DegreeSum, `Mathlib.Combinatorics.Hall.Basic, `Mathlib.Combinatorics.SetFamily.LYM, `Mathlib.LinearAlgebra.Matrix.Determinant.Basic, `Mathlib.LinearAlgebra.Matrix.Charpoly.Coeff, `Mathlib.GroupTheory.Sylow, `Mathlib.GroupTheory.OrderOfElement, `Mathlib.GroupTheory.Coset.Card, `Mathlib.SetTheory.Cardinal.Basic, `Mathlib.SetTheory.Cardinal.SchroederBernstein, `Mathlib.Logic.Function.Basic, `Mathlib.Order.FixedPoints, `Mathlib.Order.Zorn, `Mathlib.Topology.Compactness.Compact, `Mathlib.Topology.Connected.Basic, `Mathlib.MeasureTheory.Measure.MeasureSpace, `Mathlib.MeasureTheory.Integral.IntervalIntegral.FundThmCalculus, `Mathlib.Probability.Independence.Basic, `Mathlib.Probability.StrongLaw, `Mathlib.CategoryTheory.Yoneda, `Mathlib.Computability.Halting, `Mathlib.InformationTheory.Hamming, `Mathlib.Dynamics.FixedPoints.Basic, `Mathlib.Geometry.Euclidean.Triangle, `Mathlib.Data.Nat.Fib.Basic, `Mathlib.Algebra.BigOperators.Intervals, `Mathlib.Algebra.Ring.GeomSum, `Mathlib.Analysis.PSeries, `Mathlib.NumberTheory.Padics.PadicNorm, `Mathlib.Analysis.MeanInequalities, `Mathlib.NumberTheory.PythagoreanTriples, `Mathlib.Combinatorics.Additive.ErdosGinzburgZiv, `Mathlib.Analysis.SpecialFunctions.Stirling, `Mathlib.Data.Fintype.Card, `Mathlib.ModelTheory.Satisfiability, `Mathlib.Logic.Godel.GodelBetaFunction, `Mathlib.Analysis.Convex.Jensen, `Mathlib.NumberTheory.Transcendental.Liouville.LiouvilleNumber, `Mathlib.RingTheory.Polynomial.Basic]

def forced : List Name := [`Nat.exists_infinite_primes, `Nat.Prime.two_le, `irrational_sqrt_two,
  `ZMod.wilsons_lemma, `legendreSym.quadratic_reciprocity, `ZMod.pow_card_sub_one_eq_one,
  `fermatLastTheoremFour, `Nat.sum_four_squares, `Nat.bertrand, `hasSum_zeta_two, `Real.pi_gt_three,
  `Real.pi_lt_d2, `irrational_pi, `exists_deriv_eq_slope, `intermediate_value_Icc, `Complex.exists_root,
  `Differentiable.apply_eq_apply_of_bounded, `Real.exp_pos, `Real.add_one_le_exp, `Finset.exists_ne_map_eq_of_card_lt_of_maps_to,
  `SimpleGraph.sum_degrees_eq_twice_card_edges, `Finset.all_card_le_biUnion_card_iff_exists_injective,
  `Matrix.det_mul, `Matrix.aeval_self_charpoly, `Sylow.exists_subgroup_card_pow_prime, `orderOf_dvd_card,
  `Subgroup.card_subgroup_dvd_card, `Cardinal.cantor, `Function.cantor_surjective, `Function.Embedding.schroeder_bernstein,
  `zorn_le, `IsCompact.exists_isMinOn, `isPreconnected_Icc, `MeasureTheory.measure_union_le,
  `intervalIntegral.integral_eq_sub_of_hasDerivAt, `ProbabilityTheory.strong_law_ae, `CategoryTheory.yoneda_faithful,
  `ComputablePred.halting_problem, `hammingDist_triangle, `Nat.fib_add_two, `Finset.sum_range_id_mul_two,
  `Real.not_summable_one_div_natCast, `Real.summable_one_div_nat_pow, `inner_mul_le_norm_mul_norm, `Real.inner_le_nnorm_mul_nnorm,
  `ZMod.euler_criterion, `PythagoreanTriple.classification, `ZMod.erdos_ginzburg_ziv, `Int.erdos_ginzburg_ziv,
  `Stirling.tendsto_stirlingSeq_sqrt_pi, `Fintype.card_le_of_injective, `FirstOrder.Language.Theory.isSatisfiable_iff_isFinitelySatisfiable,
  `ConvexOn.map_sum_le, `Liouville.transcendental, `Polynomial.isNoetherianRing, `padicNorm.nonarchimedean,
  `Real.inner_mul_le_norm_mul_norm, `geom_sum_eq, `EuclideanGeometry.dist_sq_eq_dist_sq_add_dist_sq_iff_angle_eq_pi_div_two,
  `Function.IsFixedPt.eq, `Nat.Prime.eq_one_or_self_of_dvd, `Nat.prime_two, `Nat.prime_three, `Nat.Prime.one_lt]

def badName (n : Name) : Bool :=
  n.isInternalDetail || n.isInternal ||
  (n.toString.splitOn "match_").length > 1 || (n.toString.splitOn "proof_").length > 1 ||
  (n.toString.splitOn "._").length > 1 || (n.toString.splitOn "eq_").length > 1 && n.toString.endsWith "_def" ||
  n.toString.endsWith ".eq_1" || n.toString.endsWith "_iff_eq"

def moduleOf (env : Environment) (n : Name) : Option Name :=
  (env.getModuleIdxFor? n).map fun idx => env.header.moduleNames[idx.toNat]!

def strField (k : String) (v : String) : String × Json := (k, Json.str v)

def constJson (n : Name) : MetaM (Option Json) := do
  let env ← getEnv
  let some ci := env.find? n | return none
  unless ci matches .thmInfo _ do return none
  let sig ← try (some <$> (PrettyPrinter.ppSignature n)) catch _ => pure none
  let ty ← ppExpr ci.type
  let doc ← findDocString? env n
  let mod := moduleOf env n
  let rng ← findDeclarationRanges? n
  let axs ← collectAxioms n
  let mut used : NameSet := {}
  for c in ci.type.getUsedConstants do used := used.insert c
  if let .thmInfo t := ci then
    for c in t.value.getUsedConstants do used := used.insert c
  let usedArr := used.toArray.filter (fun c => !(badName c)) |>.map (·.toString) |>.qsort (· < ·)
  let typeUsed := ci.type.getUsedConstants.map (·.toString)
  return some <| Json.mkObj [
    ("name", toJson n.toString),
    ("signature", toJson (sig.map (fun s => s.fmt.pretty 100))),
    ("type", toJson (ty.pretty 100)),
    ("docstring", toJson doc),
    ("module", toJson (mod.map (·.toString))),
    ("line", toJson (rng.map (·.range.pos.line))),
    ("end_line", toJson (rng.map (·.range.endPos.line))),
    ("axioms", toJson (axs.map (·.toString))),
    ("uses", toJson usedArr),
    ("type_uses", toJson typeUsed)
  ]

def collect : MetaM Json := do
  let env ← getEnv
  let mut out : Array Json := #[]
  let mut seen : NameSet := {}
  for n in forced do
    if let some j ← constJson n then
      out := out.push j; seen := seen.insert n
  let mut perMod : Std.HashMap Name Nat := {}
  let mut cands : Array (Name × Name × Bool × Nat) := #[]
  for (n, ci) in env.constants.map₁.toList do
    if seen.contains n || badName n then continue
    unless ci matches .thmInfo _ do continue
    let some m := moduleOf env n | continue
    unless wantedMods.contains m do continue
    let hasDoc := (← findDocString? env n).isSome
    let len := (toString (← ppExpr ci.type)).length
    if len > 400 || len < 12 then continue
    cands := cands.push (n, m, hasDoc, len)
  -- docstring first, then shorter statements
  let sorted := cands.qsort (fun a b => if a.2.2.1 != b.2.2.1 then a.2.2.1 else a.2.2.2 < b.2.2.2)
  for (n, m, _, _) in sorted do
    let c := perMod.getD m 0
    if c >= 6 then continue
    if let some j ← constJson n then
      out := out.push j; perMod := perMod.insert m (c+1)
  return Json.arr out

#eval show MetaM Unit from do
  let j ← collect
  IO.println j.compress
