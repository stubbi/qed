# The library index

The library index holds, for a pinned library image, every declaration a proof can name, with the
keys that ADR 0057's `find_lemmas` matches a goal against, and the image's module graph and syntax,
from which `find_imports` answers (ADR 0057, decision 2 and Work 2). It is search data. No verdict,
listing or attestation reads it, and a wrong row costs an agent a compile.

Nothing reads the index yet: ADR 0057's Work 4 is its first reader. The worker that builds it in
production comes in the next pull request of Work 2, behind a setting that is off by default; this
page then lists the setting.

## What is indexed

The index covers the modules of the image's library directories (`lean_path`: 10,877 modules for
`v4.33.1-fc-9097e2f9`, ADR 0048), the same modules the library replay covered. The toolchain's own
`Init`, `Std` and `Lean` are not in it yet.

`qed-index` (`deploy/lean/index/QedIndex.lean`) imports a part's modules, with their environment
extensions and initializers, and writes for each module:

- its direct imports as its `.olean` records them, each once, the number of constants it declares
  and the tokens it adds to Lean's parser;
- one row for each declaration a proof can name: its name, kind, type and signature as Lean prints
  them (with the library's own notation), the head symbol and key path of its conclusion and of
  each side of an `=` or `↔`, the constants of its statement, its conclusion and each side, its
  explicit binders and explicit hypotheses, the axioms its closure rests on (from the `.olean`'s
  own table, so no proof is walked for them), whether it is an instance (with class and priority),
  a `simp` lemma or deprecated (with its replacement), and, for a theorem, the theorems its proof
  cites that its type does not name;
- one row for each parser the module adds to a syntax category: its name, category, priority,
  namespace when `scoped`, and the tokens it reads.

Keys are computed only for a declaration whose type is a proposition, and for an instance. Values
are never written.

Left out, and counted on the module's `end` line:

- `internal`: names with a part that starts with `_`, private names among them;
- `auxiliary`: names Lean generates (`qed_core::listing::auxiliary`: `rec`, `casesOn`, `match_1`,
  `eq_1`, `proof_1`, `mk` and the rest), and also `ctorIdx`, `ctorElim`, `ctorElimType` and
  `toCtorIdx`, which Lean v4.33 generates for an inductive type;
- `sorry`: every constant whose axioms include `sorryAx`, a theorem that rests on one included.

A constant whose axioms go beyond `propext`, `Classical.choice` and `Quot.sound` is kept and
marked (`nonstandard_axioms`); Work 4 leaves such rows out by default.

## Keys

A statement's conclusion is what is left of its type once its `∀` binders and hypotheses are
stripped. Its key path is the conclusion in preorder, after Lean's reducible unfolding
(`DiscrTree.reduceDT`), so `a ≥ b` is keyed as `b ≤ a`, `a > b` as `b < a` and `a ≠ b` as
`¬(a = b)`. Instance and implicit arguments are left out. A numeral (`OfNat.ofNat _ 2 _`) is keyed
as the literal it denotes.

The stored format is `qed_core::search::keys::Key`, one string per key, a path being a `text[]`:

| Key | String | Children |
| --- | --- | --- |
| a bound variable of a theorem, or an application of one | `*` | 0 |
| a variable of a goal (never written by the indexer) | `#` | 0 |
| anything else: a `fun`, a dependent `∀`, a sort | `◾` | 0 |
| an implication: its domain, then its body | `→` | 2 |
| a natural number literal `2` | `n2` | 0 |
| a string literal `"ab"`, as JSON | `s"ab"` | 0 |
| constant `LE.le` with 2 explicit arguments | `c2:LE.le` | 2 |
| field 0 of structure `Prod`, with 1 explicit argument | `p1:0:Prod` | 1 + 1 |

So `∀ {p : ℕ}, Nat.Prime p → 2 ≤ p` has head `LE.le` and key path `c2:LE.le n2 *`. Each key says
how many children follow it, so a path is one tree without brackets
(`qed_core::search::keys::parse_path` checks it). The goal parser and matcher of Work 4 read and
write the same strings; whichever of Work 2 and Work 4 lands second adapts to the other.

## Output and the bounded reader

`qed-index OUT MODULE...` writes `qed.library-index/v1`, one JSON object a line: a `meta` line
(format, Lean version and githash, the modules asked for), then for each module in order a
`module` line, its `decl` and `syntax` lines, and an `end` line with its counts. A row that would
pass 1,000,000 bytes is written without its texts, keys and citations and marked `truncated`. What
Lean cannot print or key is left out of the row and named in its `errors`.

The worker reads the output with `qed_core::library_index::Reader`, which refuses:

- a line over 1 MiB, its newline included, and a module whose lines pass 64 MiB together
  (ADR 0057, decision 2);
- a meta line of another format, another Lean build or other modules than were asked for;
- a module out of order, missing, or followed by lines;
- counts that do not add up: a module's rows and what was left out must make its constants;
- a key path that does not read as one tree, a name twice in a module, a kind Lean does not have.

It applies QED's own rules again: a row that `listing::auxiliary` calls auxiliary, or whose axioms
include `sorryAx`, is dropped and counted. `qed-verify library-index read --index FILE MODULE...`
runs the reader on an output and prints what each module holds.

## Parts and steps

`qed-verify library-index plan --env ENV` packs the library's modules, in name order, into parts of
at most 256 MiB of `.olean` and 400 modules (`qed_verify::library_index::plan`). Each part is one
step: `qed-index` in the step sandbox, with the pinned image, no submitted input, the 1,800 s step
limit, the step's memory limit and the 4 GiB output cap (`docs/operations.md`). `qed-index` is
built by `deploy/lean/build-index.sh` with the pinned Lean, in a Lake project of its own, so the
binaries the replay keys stay as they are.

## Tables

Migrations `0470` to `0474`, keyed by the image digest. Every row of a module or a declaration
carries the image's basis under ADR 0058, decision 1 (`given` for `v4.33.1-fc-9097e2f9`'s image
`ab24a654…`, `replayed` for any other), and its digest.

| Table | Holds |
| --- | --- |
| `library_indexes` | one row per image digest: environment, image, basis, format, Lean build, state (`building`, `ready`, `superseded`) |
| `library_index_parts` | one row per part: its modules, its lease and run, attempts and interruptions, what its step measured |
| `library_index_modules` | the module graph: each module's imports, counts and tokens |
| `library_index_decls` | one row per declaration, with indexes on the head of its conclusion and of each side |
| `library_index_syntax` | the parsers each module adds |
| `library_index_uses` | how many library proofs cite each name, each citing proof once |

`qed_core::db::library_index` builds and reads them:

- `begin` makes the index of a digest and its parts, once, and supersedes the environment's
  indexes of other digests. `ready` answers for one digest only, so a request for a new digest is
  never answered from the old index, and `prune` deletes a superseded index's rows in batches.
- `claim` takes a part with a lease: one that waits, or one whose worker stopped renewing its
  lease. Such a takeover uses no attempt for a part's first 40 interruptions, so worker restarts
  cost time and nothing else. `heartbeat` renews the lease.
- `load` writes a part's rows, adds its use counts and marks it loaded, in one transaction fenced
  by the part's run: a worker whose lease ran out writes nothing, and a part is loaded whole or not
  at all. The index is ready when every part is loaded.
- `fail` sends a part back after a backoff, and leaves it a fault after 3 failed steps.

## Checks

- `scripts/library-index-check.sh`, run by `.github/workflows/library-index.yaml` on a push that
  changes the indexer, compiles the fixture of `crates/qed-verify/tests/fixtures/library-index`
  with the pinned Lean, indexes it and checks the module graph against the sources' imports, what
  is left out (auxiliary and private names, a `sorry` theorem and a theorem resting on it), the
  marked axiom, keys of `≥` and `≠`, the attributes, the citations and the syntax, then reads the
  output with QED's reader.
- `qed_core::library_index` and `qed_core::search::keys` test the reader's bounds and checks and
  the key format; `qed_core::db::library_index` tests the tables against Postgres.
