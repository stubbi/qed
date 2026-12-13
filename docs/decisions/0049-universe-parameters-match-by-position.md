# 0049: A statement matches up to renaming its universe parameters in order

Status: proposed, 13 Dec 2026. Amends the pair check in `docs/verification.md` ("Its universe
parameters must equal the target's") for the statement style of a pair. The same-name style is
unchanged.

## Context

The Left to Solve item `mo-130339` failed on 13 Dec 2026 with `analyze: statement mismatch:
OMA.solution does not state OMA.S_mo_130339.main (nor its negation)`. The challenge declares
`universe u` and `theorem main : ∀ (p : ℕ) [Fact p.Prime] (X : Scheme.{u}) …`. The solution
declares `universe u` too and states `theorem OMA.solution : type_of% @OMA.S_mo_130339.main`.

Lean names universe parameters as follows, measured with Lean 4.33.1:

- A declaration's parameters from `universe` commands are listed in the order those commands
  declared them, whatever order the type uses them in. With `universe w v u`, a theorem whose
  binders are `Type u`, `Type v`, `Type w` is `a1.{w, v, u}`.
- `type_of% @main` instantiates `main` with fresh level metavariables. Lean turns them into new
  parameters `u_1`, `u_2`, … in the order the type first uses them, even when `universe u` is in
  scope. The solution of `mo-130339` is `OMA.solution.{u_1}`; its type is `main`'s with `u_1` for
  `u`.

QED's hashes keep universe parameter names (`type_sha256`: "universe levels by parameter name"),
and the pair check compares the type hash and then the parameter lists by name. So the solution's
type hash differs from the target's, and the item fails. `lake comparator` (v4.36.0,
`Lake/Check/Compare.lean`) compares `ConstantVal`s with `==`, names and types included. On exports of
a minimal pair it rejects the `type_of%` solution with `Challenge and solution theorem statement do
not match` and accepts the same theorem written with `Type u`.

A scan of the 66,260 items of the Left to Solve batch (`lefttosolve2/open-math-agents` at
`44812125`), reading each target's declaration and the `universe` and `variable` commands of its
file, finds 1,636 targets with named universe parameters. Every one of their solutions uses
`type_of%` without universe arguments, so every one fails on names alone:

| Target's parameters | Items |
| --- | --- |
| One | 1,051 |
| Several, first used in the order they are listed | 436 |
| Several, first used in another order | 149 |

The scan reads source text, so these counts are estimates. Of the 200 items finished on
13 Dec, `mo-130339` is the only one in these rows, and it is the only one that failed.

## Decision

1. **Renaming in order.** In a pair of the statement style, a theorem `s.{v₁, …, vₙ}` states the
   target `t.{u₁, …, uₙ}` when its type, with every `vᵢ` replaced by `uᵢ` at once, is the
   target's type, its negation, or for a `def … : Prop` target the constant `t.{u₁, …, uₙ}` or its
   value. The two lists must have the same length.
2. **Still a mismatch:** a different number of parameters; a type that uses the parameters in
   another order, so that only a permutation would match; a theorem at fewer or fixed universes
   (`Sort 0`, `t.{u, u}`); a parameter list that names one parameter twice; a type that mentions a
   level parameter its own list does not declare.
3. **What the run records.** The pair's `type_sha256` and `statement_sha256` are computed in the
   target's names. For a proof they are the target's own hashes, as the listing already says that
   a pair's statement is the challenge's. The sealed solution export keeps the theorem's own names.
4. **The comparator's copy.** QED already gives `lake comparator` a copy of the solution export in
   which the theorem is renamed to the target. In that copy QED now also renames the theorem's
   universe parameters to the target's, in its type and in its proof, by adding new level and
   expression lines. The comparator compares and kernel-checks that copy as before.
5. **The same-name style is unchanged.** There a solution declares the challenge's theorem again,
   under its name, for `lake comparator`, which compares universe parameters by name.

## Why renaming in order is the same claim

A universe-polymorphic constant `t.{u₁, …, uₙ} : T` is one statement for every list of `n`
levels. Its parameters are bound in that list and instantiated by position: `t.{ℓ₁, …, ℓₙ}` has
the type `T` with `ℓᵢ` for `uᵢ`. The names mean nothing outside the declaration; Lean's kernel
never compares them between two declarations.

If `s.{v₁, …, vₙ}` has the type `T` with `vᵢ` for `uᵢ`, then for every list of levels
`s.{ℓ₁, …, ℓₙ}` has the type of `t.{ℓ₁, …, ℓₙ}`. So `s` proves every instance of the target, and it
can stand wherever `t` stands, with the same universe arguments. That is the target's claim.

A permutation also proves every instance, at other positions: `s.{ℓ₂, ℓ₁}` would prove
`t.{ℓ₁, ℓ₂}`. Where `s` stands for `t` its arguments would have to be reordered, and the record
would have to say how. This decision does not admit permutations. The 149 items above stay
rejected; a later decision can admit them with the permutation recorded.

Fewer parameters, or fixed levels, prove only some instances. The attacks
`a06_universe_specialised` and `n07_universe_disproof` stay rejected.

## Consequences

- The 1,487 items of the first two rows above no longer fail on universe names. They pass if
  everything else holds.
- `type_sha256` of a pair's listed theorem uses the target's universe names. `docs/verification.md`
  says so.
- The comparator derivation (`qed-verify comparator-derive`, ADR 0035) takes the target's universe
  names as `--universe` arguments. A worker and a verify image from before this change give and
  read none, and derive the same bytes as before. A verify image from before this change, run by a
  newer worker for a pair that needs renaming, does not know `--universe` and faults the advisory
  comparator step. Only such pairs are affected.
- The pair check is the trusted side of the boundary in `docs/verification.md`, so this change
  gets a second reviewer. The kernels still check the solution's theorem with its own names. The
  renaming reads only QED's parse of the export.
- New tests: unit tests of the pair check with renamed, swapped, extra, fewer, fixed, duplicated
  and undeclared parameters, and of the comparator's copy; attack fixtures
  `n22_universe_swapped`, `n23_universe_diagonal` and the passing pair `good_universe` for the
  attack corpus.
