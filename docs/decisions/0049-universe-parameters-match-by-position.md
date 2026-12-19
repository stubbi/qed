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
- These names stay in the order Lean created them, also past nine: with eleven, the export lists
  `u_1, …, u_9, u_10, u_11`. Lean's `sortDeclLevelParams` (`Lean/Elab/DeclUtil.lean`) sorts by
  `Name.lt`, which puts `u_10` before `u_2`, only the parameters that are not among the
  elaborator's level names, and `type_of%`'s are among them.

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
   level parameter its own list does not declare. A renaming is also refused when a name on either
   side is not one plain part in QED's sense (`export::plain_name`: a character Rust counts as
   alphabetic, or `_`, then characters it counts as alphanumeric, `_`, `'`, `!` or `?`). This is
   not Lean's rule for quoting, which quotes `«λ»` and `«ж»` and does not quote `℘`; it is the set of
   one-part names that both of QED's readers spell the same way. QED's parser quotes other parts
   (`«a.b»`) and spells the two-part `«1a».«2b»` and the one-part `1a».«2b` alike. A reader that does
   not quote spells the two-part `a.b` and the one-part `«a.b»` alike. A name that is not plain is
   allowed only when nothing is renamed, that is when the theorem's list is the target's.
3. **Position is the declared list's.** QED reads the `i`-th parameter of the theorem's list as the
   `i`-th of the target's, in the order the exports list them, which is the order `t.{…}`
   instantiates. It does not guess an order from the names. A list that Lean stored in another
   order, at any number of parameters, is a mismatch.
4. **What the run records.** The pair's `type_sha256` and `statement_sha256` are computed in the
   target's names. For a proof they are the target's own hashes, as the listing already says that
   a pair's statement is the challenge's. The sealed solution export keeps the theorem's own names.
   When the names differ, the analyze step's outputs say which were read as which
   (`universe_parameters`, with `own` and `read_as`), and its log has a line for it; the comparator
   step's outputs record the same pair for its copy. A passing run without a renaming records
   exactly what it recorded before, so its digests do not change. A rejection can read
   differently: a theorem with another number of universe parameters (`a06_universe_specialised`)
   was rejected with "does not state …" and is now rejected with "has universe parameters […],
   the target […]", because the count is checked first.
5. **The comparator's copy.** QED already gives `lake comparator` a copy of the solution export in
   which the theorem is renamed to the target. In that copy QED now also renames the theorem's
   universe parameters to the target's, in its type and in its proof, by adding new level and
   expression lines. The comparator compares and kernel-checks that copy as before.
6. **A counted comparator always runs.** When the comparator counts and its copy cannot be made,
   the step faults, as ADR 0035 already has it for the advisory derivation. Before this change any
   such error was recorded as "not applicable", and `RunResult::of_steps` leaves those steps out, so
   a submission could switch the counted comparator off: a theorem named
   `QED.Statement.main.helper` put the target's name in the solution's export, and the copy refused
   any export that had the name. The copy now refuses only an export that declares a constant of
   the target's name, and otherwise names the proof with the entry the export has. Lean adds such
   entries to honest exports: a `match` in the target's statement makes `main.match_1`. Where the
   comparator is advisory, an error stays "not applicable", except under the derivation canary of
   ADR 0035, where it was and stays a fault.
7. **The same-name style is unchanged.** There a solution declares the challenge's theorem again,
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
  pair check reads QED's parse of the export. The comparator's copy is written from the export's
  lines by a reader that spells names without quoting, and that spelling is not one to one (it
  spells `«».u`, an empty part then `u`, as `u`). So the copy matches universe parameters by the
  name entries the theorem declares, compares names by their parts, and takes each target name as
  a one-part name. Decision 2 keeps the renaming to names that QED's parser spells like no other.
- New tests: unit tests of the pair check with renamed, swapped, extra, fewer, fixed, duplicated,
  undeclared and non-plain parameters, of the comparator's copy, of what the run records, and of a
  counted comparator whose copy cannot be made; attack fixtures `n22_universe_swapped`,
  `n23_universe_diagonal`, `n24_universe_alike_names`, `n25_universe_undeclared_lookalike`,
  `n26_target_name_taken` and the passing pair `good_universe` for the attack corpus.
