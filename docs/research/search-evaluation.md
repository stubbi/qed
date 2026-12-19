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

**MathlibQR.** 946 questions about 200 Mathlib declarations, in six styles: `q1a_lean`, the
statement in Lean; `q1b_latex`, the statement in LaTeX; `q1c_natural`, the statement in words;
`q2_slogan`, a short slogan; `q3_nickname`, the result's common name; and `q4_special_case`, a
special case of it. Not every target has every style. It comes from LeanSearch v2
(`frenzymath/LeanSearch-v2`, `benchmark/MathlibQR.json` at commit `94f4888c`, Apache-2.0). The tool
refuses any other file.

QED lists theorems only. 112 of the 200 targets are structures, classes, definitions, instances
or inductive types, which search can never return, and 2 are theorems the corpus lacks. The
report therefore has two rows: *a listed theorem*, the 388 queries about the other 86 targets,
whose answer QED could list, and *every query*, for comparison with numbers measured over the
whole set.

**Statements.** 1000 Mathlib theorems picked by a hash of their names, each asked as the statement
someone would paste: the Lean signature after the name, as Mathlib writes it, with its notation
(`{p : ℕ} : Nat.Prime p → 2 ≤ p`). Any theorem whose printed type is the same counts as an
answer. It is run through search and through `find_statement`.

**Premises.** Theorems asked for the theorems their proofs cite, and a subset whose proof cites
one theorem. `docs/research/premise-retrieval.md` describes them and their results. With them
on, as by default, the theorems they ask about (about 1,350) are loaded without the constants
their proofs cite, so how often a theorem is used does not count those citations. That changes
the database the other sets search a little. Against #317's run, R@10 on MathlibQR and on the
statements is the same; R@1 and MRR move by up to 0.008 between runs of the same code anyway,
since the partial stage ranks an unordered 2,000 matches. `--premises 0 --closing 0` loads the
corpus unchanged.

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

Full text is the search of `main` at `ad7fe07e` (run 50475899845, commit `24c12e44`, which only
adds the benchmark). Constants is the structural lane at weight 4 (run 50480527776, commit
`5320c3c0`). R@10 and MRR; the queries of MathlibQR counted are those whose answer QED lists.

| Set | Queries | Full text R@10 | MRR | Constants R@10 | MRR |
| --- | ---: | ---: | ---: | ---: | ---: |
| MathlibQR, a listed theorem | 388 | 0.124 | 0.091 | 0.332 | 0.243 |
| MathlibQR, a listed theorem, test split | 166 | 0.133 | 0.113 | 0.337 | 0.235 |
| MathlibQR, every query | 946 | 0.051 | 0.037 | 0.136 | 0.100 |
| Statements through search | 1000 | 0.069 | 0.059 | 0.862 | 0.691 |
| Statements through search, test split | 493 | 0.063 | 0.053 | 0.860 | 0.687 |
| Statements through `find_statement` | 1000 | 0.422 | 0.409 | 0.812 | 0.790 |
| Statements through `find_statement`, test split | 493 | 0.426 | 0.407 | 0.817 | 0.792 |

The 95% margin of R@10 is about ±0.05 on MathlibQR's 388 queries and ±0.03 on the statements.
Every gain is many times that.

By style, MathlibQR, a listed theorem, R@10:

| Style | Queries | Full text | Constants |
| --- | ---: | ---: | ---: |
| `q1a_lean`, a Lean statement | 86 | 0.221 | 0.628 |
| `q1b_latex`, LaTeX | 86 | 0.047 | 0.267 |
| `q1c_natural`, an informal statement | 85 | 0.059 | 0.235 |
| `q2_slogan` | 84 | 0.143 | 0.250 |
| `q3_nickname` | 26 | 0.308 | 0.346 |
| `q4_special_case` | 21 | 0.000 | 0.095 |

Prose gains too: its words resolve to the constants whose names end in them (`continuous`,
`compact` for `IsCompact`, `prime`).

### The weight

`search::STRUCTURAL_WEIGHT` was chosen on the dev split (run 50476903832, commit `e7d19276`,
`--structural 0,1,2,4,8`):

| Weight | MathlibQR R@10 | MRR | Statements R@10 | MRR |
| ---: | ---: | ---: | ---: | ---: |
| 0 | 0.113 | 0.074 | 0.073 | 0.062 |
| 1 | 0.315 | 0.229 | 0.759 | 0.526 |
| 2 | 0.324 | 0.242 | 0.826 | 0.624 |
| 4 | 0.329 | 0.248 | 0.868 | 0.690 |
| 8 | 0.324 | 0.238 | 0.880 | 0.716 |

4 is best on MathlibQR. 8 finds a few more statements, but informal statements fall at it
(`q1c_natural` MRR 0.163 at 4, 0.127 at 8).

### Time

Median and p95 milliseconds on the workflow's runner, against a Postgres on the same machine
(run 50480527776):

| Call | Full text | Constants |
| --- | ---: | ---: |
| search, MathlibQR queries | 80 / 148 | 133 / 254 |
| search, statements | 239 / 558 | 444 / 830 |
| `find_statement` | 791 / 1017 | 908 / 1222 |

A first version that unnested the query's constants for every row took 185 / 397 ms on MathlibQR;
one array overlap per mention brought it to the times above. The runner's speed varies between
runs: on the next run of the same code (50482372336) full text took 147 / 266 ms and constants
232 / 463 ms on MathlibQR. Compare times within one run.

The set *long queries* has no answers and is timed only: queries of 300 characters, the longest
`q` search takes (`search::QUERY_CHARS`), made of words that end many names, of names, of LaTeX
commands whose braces never close, and of notation. The lane reads at most 64 mentions and
resolves them to at most 256 constants, the rarest first. Median and p95 ms, four queries each
(run 50485979435, commit `275d1068`, where MathlibQR took 114 / 211 ms with full text and
192 / 382 ms with constants):

| Long query, 300 characters | Full text | Constants |
| --- | ---: | ---: |
| words that end many names | 520 / 579 | 1453 / 1760 |
| names | 609 / 1164 | 619 / 1013 |
| unclosed LaTeX | 124 / 136 | 145 / 170 |
| notation | 333 / 391 | 447 / 506 |

Common words cost the lane most, about 2.8 times full text, since each resolves to many
constants that every candidate is scored against. The same run timed queries of 4,000 characters
at 4 to 7 s with full text alone and up to 8 s with constants, each holding a database connection
that long. The API and MCP now refuse a `q` longer than 300 characters with a 400 and a next step,
and the eval times 300 only.

### What limits full text

271 of the 388 MathlibQR queries with a listed answer match no theorem with every word, and more
than 2,000 with some. The partial stage then ranks the first 2,000 matches the index returns, in
no order (`search::MATCH_CAP`), so the answer is often not among those ranked. The lane does not
change that stage; it adds the theorems that name the query's rare constants beside it. The full
text rows of two runs of the same code differ by up to 0.012 R@10 for the same reason: which
2,000 the index returns depends on the database.

## Reading the numbers against other systems

The public search index of `aqora-io/pisa` measured, on the same corpus and benchmark, its
lexical lane at R@10 0.434 and its lexical lane fused with dense vectors at 0.666, on 922 queries
with an answer over every declaration kind (`search/eval/v4.36.0-54500a67-qdrant.md` in that
repository), and 0.752 fused after its descriptions were written again with Claude Haiku 5.5. Its
lexical lane also indexes descriptions a language model wrote for each declaration, so 0.434 is
lexical search over more text than QED has. Its structural lane, over the conclusion's constants,
scored 0 on MathlibQR as a lane of its own; QED's lane is a ranking feature over every constant
of the statement and the query's words. QED's *every query* row (0.136) counts as misses the 558
queries about declarations QED does not list (classes, definitions, instances, structures,
inductive types) or the corpus lacks; on the 388 it can answer it reaches 0.332. ADR 0054 proposes the dense lane.
