# Search evaluation

How well the registry's search finds a theorem that someone describes, and how well
`find_statement` finds a theorem from its statement. The benchmark lives in
`crates/qed-search-eval`; the workflow `Search eval` (`.github/workflows/search-eval.yaml`) runs it
on every push that changes search and puts the report in the run's summary.

## What it measures

The tool loads a corpus into an empty database, as the worker would list it, and sends each query
through the same functions the site, `GET /api/v1/theorems`, `POST /api/v1/statements/find` and
the MCP tools `search_theorems` and `find_statement` call. For each query it records the rank of
the first right answer among the first 50 hits.

| Metric | Meaning |
| --- | --- |
| R@k | Share of queries with a right answer in the first k hits |
| MRR | Mean of 1/rank over the first 50 hits; a miss counts 0 |
| nDCG@10 | Discounted gain of the first right answer within 10 hits |

The report gives a 95% margin for R@10 (1.96 times the binomial standard error), so two runs that
differ by less than it are the same.

### Query sets

**MathlibQR.** 946 questions about 200 Mathlib declarations, in six styles: an informal question,
a precise question, an informal statement, a formal statement in Lean, an informal description
of a definition and a precise one. It comes from LeanSearch v2 (`frenzymath/LeanSearch-v2`,
`benchmark/MathlibQR.json` at commit `94f4888c`, Apache-2.0). The tool refuses any other file.

QED lists theorems only. 80 of the 200 targets are structures, classes, definitions, instances
or inductive types, which search can never return. The report therefore has two rows: *a listed
theorem*, the queries whose answer QED could list, and *every query*, for comparison with
numbers measured over the whole set.

**Statements.** 1000 Mathlib theorems picked by a hash of their names, each asked as the statement
someone would paste: the Lean signature after the name, as Mathlib writes it, with its notation
(`{p : ℕ} : Nat.Prime p → 2 ≤ p`). Any theorem whose printed type is the same counts as an
answer. It is run through search and through `find_statement`.

Each query falls in a dev or a test split by its hash. Tune on dev; report test and every query.

### Corpus

The declarations of Lean v4.36.0 with Mathlib `54500a67`, Batteries, Physlib and their
neighbours, 450,222 in all, as one public search index exported them
(`aqora-io/pisa`, release `index-v4.36.0-54500a67`, MIT or Apache-2.0; its NOTICE is kept beside
the report). Production does not list Mathlib, and building QED's own export of Mathlib in a
workflow costs too much, so the benchmark borrows this export.

Its records print types without notation (`pp.notation false`, full names). The tool rewrites
each into the form QED's printer writes (`crates/qed-search-eval/src/sugar.rs`): core infix
notation, `¬`, `∈`, `∃ x, p`, `↑x`, bracketed binders, field access `x.f` as `T.f x`. About 1.5%
of the types use forms it does not parse and keep the export's text; the report counts them.
QED's printer writes some things otherwise, so the tokens in the index are close to production
but not the same:

- `∃` binders keep their types in QED and lose them here when the export dropped them.
- Coercions are `↑x` here; QED prints the coercion function by name in some places.
- Theorems keep their docstrings. The production feed has none for most libraries, so the
  docstring weight counts for more here than it does on the site.

## How to run it

On GitHub, push a change to a path the workflow lists, or start it from the Actions tab. The
summary of the run has the report; the artifact `search-eval` has the report, one record per
query and the corpus's NOTICE.

Locally, on Linux, against an empty database such as the one `scripts/dev-db.sh` starts, with
`DATABASE_URL` set to the URL it prints:

```bash
scripts/search-eval.sh target/search-eval
```

It needs about 3 GB of disk for the corpus and the database. `--loaded` searches a database
loaded by an earlier run.

## Results

Numbers from the workflow, on the test split and on every query. Before is `main` at `ad7fe07e`.

(Filled in from the first run.)

## Reading the numbers against other systems

A public search index for Lean measured its lexical lane at R@10 0.434 on MathlibQR and its
lexical lane fused with dense vectors at 0.666, on 922 scored queries over every declaration
kind. Its lexical lane also indexes descriptions a language model wrote for each declaration, so
0.434 is lexical search over more text than QED has. QED's *every query* row is the closer
comparison, and QED cannot answer the queries about definitions and structures at all.
