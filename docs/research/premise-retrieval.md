# Premise retrieval

How often QED's search puts the theorems a real proof cites among its first results, when it is
asked with that proof's statement. This is the baseline ADR 0057 asks for as its first piece of
work, before a lane built for goals. The sets live in `crates/qed-search-eval/src/premises.rs`
and run in the `Search eval` workflow beside MathlibQR (`docs/research/search-evaluation.md`), on
the same corpus, loaded the same way.

## What it measures

### The sets

**`premises`.** Mathlib theorems drawn by a hash of their names. Each area of Mathlib
(`Mathlib.Algebra`, `Mathlib.Topology`, …) gives a share in proportion to its size, and at least
5. The areas that hold tooling (`Deprecated`, `Lean`, `Mathport`, `Tactic`, `Testing`, `Util`)
give none. A theorem qualifies when it is not an instance, not deprecated, and its proof cites at
least one answer.

Its answers are the theorems its proof cites. The corpus records, for each declaration, the
constants its proof term uses (`value_refs`, Lean's `getUsedConstantsAsSet` of the value, private
and internal names left out by the exporter). The answers are those constants:

- less the constants its type names;
- kept only when QED lists them, so no definitions, structures or constructors;
- less instances, which type class resolution finds and nobody names;
- less the theorem's own module, since a new theorem has no module-mates in the library;
- less the 50 theorems proofs across the corpus cite most. Those are the plumbing elaboration puts
  into proofs (`congrArg`, `of_eq_true`, `Eq.mpr`'s lemmas and the like). The report lists the
  first of them with their counts.

A theorem with an answer whose printed statement is its own is a restatement, and is left out.
The comparison is of the printed text as it stands, so a restatement that differs only in a bound
variable's name or in spacing stays in, and its answer counts as found when a lane finds it. Such
a near-restatement has the same shape, so `find_statement` would put its answer first. It puts
the answer first for 18 of the 340 `closing` queries (Recall@1 0.053), and its Recall@1 on
`premises` is 0.012, so near-restatements lift recall by at most about that much.

**`closing`.** Theorems drawn the same way whose proof cites exactly one theorem and no other,
plumbing included. That theorem is the answer. It is what `exact?` would find, and what a goal
lane should find best.

Each theorem falls in a dev or a test split by its hash, as the other sets do. No weight or
threshold here was chosen by its numbers, so the report gives every query and the test split.
The test split is no longer unseen, though: the sketch was fixed after two runs on these sets
(a bug a reviewer found in its code, under Results), and its author has read both splits' numbers.
Work 2 should be judged on a fresh draw, with another salt for the hash, or on Left to Solve's
set.

### Guarding against leaks

- Results leave out the theorem and every theorem of its module, as if it were new.
- The database is loaded without the proofs of the theorems asked about, so their citations do not
  count in how often a theorem is used (`web_usage_stats`), which search ranks by.
- The `statement` and `target` queries carry no name. The `named` query shows what a leaked name
  adds.
- Results can include theorems the theorem's imports do not reach, or that Mathlib proves later.
  They take a place a right answer could have had, so they only lower recall.

### Queries

| Query | What is sent | Example |
| --- | --- | --- |
| `named` | The signature as Lean prints it with notation, name first | `Nat.Prime.two_le {p : ℕ} : Nat.Prime p → 2 ≤ p` |
| `statement` | The same without the name | `{p : ℕ} : Nat.Prime p → 2 ≤ p` |
| `target` | What follows the signature's colon, the goal an agent sees | `Nat.Prime p → 2 ≤ p` |
| `term` | The statement as a term, for the conclusion lane | `∀ {p : Nat}, Nat.Prime p → LE.le 2 p` |

Search takes the first 300 characters of a query, as `GET /api/v1/theorems` does.
`find_statement` takes the whole statement.

### Lanes

| Lane | What it is |
| --- | --- |
| search, full text alone | `search_theorems` with `Lanes::LEXICAL`: name, words, docstring, statement text |
| constants lane alone | The structural lane of #317 by itself: theorems that name the query's rarest constants, ranked by the weight of the constants they name, then by use. Benchmark code; search never runs it alone |
| search + constants ×4 (today) | `search_theorems` as it ships |
| find_statement | `find_statement` with the statement: same statement, same shape, then similar ones |
| conclusion match (sketch) † | A type-directed lane, in the benchmark only (below) |
| today + conclusion match, fused † | Reciprocal rank fusion, k = 60, of today's search and the sketch |
| constants lane + conclusion match, fused † | The same fusion of the constants lane alone and the sketch: a goal lane without full text |

There is no dense lane to measure: ADR 0054 proposes one and nothing has built it.

**The sketch** (`crates/qed-search-eval/src/conclusion.rs`) reads each theorem's statement as a
term, strips its binders and hypotheses, and keys its conclusion in preorder: each application as
its head constant with its number of explicit arguments, each of the theorem's variables as a
wildcard. A goal is keyed the same way, its variables as locals that only a wildcard matches. A
theorem matches in one of two ways:

- **closes**: its conclusion matches the goal's whole conclusion, each wildcard standing for one
  subterm. This is the instantiation check `exact?` makes, and the one Loogle makes for a
  conclusion pattern;
- **rewrites**: one side of its `=` or `↔`, of at least two keys, matches a subterm of the goal's
  conclusion or of a hypothesis. This is what `rw?` looks for.

A match scores the specificity of what matched: the sum, over its constants, of
`ln(1 + statements / statements naming it)`. Ties go to the theorem more proofs cite. Like Lean's
`DiscrTree`, it does not check that one variable matches the same subterm twice. Unlike it, it
sees only explicit arguments, since printed text shows no others, and it does not unfold
reducible definitions or instances. It reads the corpus's statement printed with full names and
without notation, so it measures the matcher, not the parsing of the goal text an agent would
send (ADR 0057 has QED read that text). Its times are in memory and are not a database's.

### Metrics

| Metric | Meaning |
| --- | --- |
| Recall@k | The share of a query's answers among its first k results, averaged over queries |
| any@10 | A query with some answer among its first 10 results: R@10 as MathlibQR reports it |
| all@10 | A query with every answer among its first 10 results |
| MRR | Mean of 1 / the rank of the first answer, within 50 |
| p50, p95 | Time per query, in milliseconds |

The ± is half a 95% interval for Recall@10.

**How times are taken.** Every lane that asks the database (full text, the constants lane,
today's search, `find_statement`) runs 8 queries at once against the one Postgres on the runner
(`CONCURRENCY` in `premises.rs`), as MathlibQR's and the statement set's queries do (`run.rs`). Its
times include waiting on the other 7, and they compare with MathlibQR's of the same run. The
sketch runs in memory, one query at a time, with no database. A fused row's time is its database
lane's time plus the sketch's. The tables mark the rows with in-memory time (†).

## How to run it

The same command as the other sets (`docs/research/search-evaluation.md`). `--premises N` and
`--closing N` choose the set sizes, 1,000 and 300 by default; `--premises 0 --closing 0` leaves
premise retrieval out. Each query's outcome under each lane goes to `--premise-records`, one JSON
object a line, with the ranks at which its answers were found. The workflow uploads it as
`premises.jsonl`.

## Results

Run [50528497794](https://github.com/stubbi/qed/actions/runs/50528497794) at `8fe47955`, 19
December 2026. Two runs before it, at `88f01ace` and `0b004173`, had a bug in the sketch: a
theorem variable applied to arguments (`f x`) was keyed wrongly and matched nothing. The constants
lane and today's search gave the same recall in all three runs, to within 0.001; full text and
`find_statement` vary a little from run to run (see Limits). Search on MathlibQR
took 139 ms at the median and 271 ms at p95 in this run.

### `premises`

1,016 theorems out of 144,247 that qualify, from 27 areas. Answers per query: median 2, mean
4.6, most 95. 132 restatements were left out. 178 of the 1,016 statements are longer than 300
characters and were cut for search.

Every query, by the statement without its name (`term` for the sketch):

| Lane | Recall@1 | Recall@10 | Recall@50 | any@10 | all@10 | MRR | p50 ms | p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| search, full text alone | 0.002 | 0.003 ± 0.003 | 0.004 | 0.009 | 0.002 | 0.006 | 233 | 495 |
| constants lane alone | 0.013 | 0.043 ± 0.010 | 0.090 | 0.109 | 0.016 | 0.055 | 13 | 34 |
| search + constants ×4 (today) | 0.013 | 0.050 ± 0.010 | 0.116 | 0.130 | 0.021 | 0.066 | 511 | 914 |
| find_statement | 0.012 | 0.039 ± 0.010 | 0.062 | 0.085 | 0.019 | 0.049 | 935 | 1272 |
| conclusion match (sketch) †, `term` | 0.027 | 0.079 ± 0.014 | 0.132 | 0.149 | 0.049 | 0.082 | 2 | 6 |
| today + conclusion match, fused † | 0.019 | 0.093 ± 0.015 | 0.178 | 0.185 | 0.050 | 0.090 | 515 | 919 |
| constants lane + conclusion match, fused † | 0.021 | 0.090 ± 0.015 | 0.166 | 0.180 | 0.050 | 0.091 | 15 | 36 |
| the same, by the `target` † | 0.025 | 0.090 ± 0.015 | 0.161 | 0.172 | 0.054 | 0.087 | 8 | 22 |
| dense | not built | | | | | | | |

† The sketch's time is in memory, one query at a time; a fused row adds it to its database
lane's time, taken 8 queries at once. A conclusion lane in Postgres would add its own candidate
query, which nothing here measures.

Recall@10 by query, with p50 / p95 ms:

| Lane | `named` | `statement` | `target` |
| --- | --- | --- | --- |
| search, full text alone | 0.003 (262 / 553) | 0.003 (233 / 495) | 0.013 (57 / 180) |
| constants lane alone | 0.041 (14 / 51) | 0.043 (13 / 34) | 0.043 (5 / 18) |
| search + constants ×4 (today) | 0.054 (592 / 988) | 0.050 (511 / 914) | 0.046 (82 / 325) |
| today + conclusion match, fused † | 0.097 (594 / 993) | 0.093 (515 / 919) | 0.084 (85 / 329) |
| constants lane + conclusion match, fused † | 0.091 (17 / 55) | 0.090 (15 / 36) | 0.090 (8 / 22) |

### `closing`

340 theorems out of 12,505 that qualify; one answer each, so any@10 and all@10 equal Recall@10.

| Lane | Recall@1 | Recall@10 | Recall@50 | MRR | p50 ms | p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| search, full text alone | 0.003 | 0.006 ± 0.008 | 0.009 | 0.003 | 211 | 446 |
| constants lane alone | 0.029 | 0.094 ± 0.031 | 0.150 | 0.048 | 11 | 25 |
| search + constants ×4 (today) | 0.032 | 0.106 ± 0.033 | 0.182 | 0.054 | 427 | 829 |
| find_statement | 0.053 | 0.076 ± 0.028 | 0.100 | 0.060 | 930 | 1254 |
| conclusion match (sketch) †, `term` | 0.088 | 0.191 ± 0.042 | 0.279 | 0.122 | 2 | 6 |
| today + conclusion match, fused † | 0.056 | 0.209 ± 0.043 | 0.344 | 0.103 | 428 | 830 |
| constants lane + conclusion match, fused † | 0.056 | 0.203 ± 0.043 | 0.315 | 0.100 | 14 | 28 |
| the same, by the `target` † | 0.071 | 0.203 ± 0.043 | 0.374 | 0.118 | 7 | 22 |

With the name, today's search finds 0.126; by the `target`, 0.112.

### Test split

The split ADR 0057 sets its bars on, Recall@10:

| Lane | `premises` (531) | `closing` (163) |
| --- | ---: | ---: |
| search + constants ×4 (today), `statement` | 0.050 ± 0.015 | 0.110 ± 0.048 |
| conclusion match (sketch) † | 0.067 ± 0.018 | 0.239 ± 0.065 |
| today + conclusion match, fused †, `statement` | 0.082 ± 0.019 | 0.270 ± 0.068 |
| constants lane + conclusion match, fused †, `target` | 0.079 ± 0.019 | 0.270 ± 0.068 |

### Reading them

- **Today's search finds few premises.** It puts 5% of the answers among its first 10 results,
  and has one there for 13% of the queries. Full text finds almost none: a statement's words are
  its own, and a premise's are another theorem's. What search finds, it finds by the constants
  lane.
- **A leaked name adds little.** `named` and `statement` differ by less than the margin in every
  lane. These sets do not need the name hidden to be honest, but the report keeps both.
- **The target is as good as the statement and far cheaper.** For today's search, Recall@10
  0.046 against 0.050, at p95 325 ms against 914 ms. Long statements are what make search slow:
  the statements set of the same run takes 872 ms at p95.
- **The conclusion match finds what search does not.** Of the `premises` queries with an answer
  among the first 10, 36 have one from both, 96 from today's search only, 115 from the sketch only
  (`closing`: 12, 24, 53). Fusing them raises Recall@10 from 0.050 to 0.093 on `premises` and
  from 0.106 to 0.209 on `closing`.
- **Full text adds nothing to a goal lane.** The constants lane and the sketch fused, by the
  target, come within 0.003 of today's search and the sketch fused on `premises`, and within 0.006
  on `closing`, at 22 ms p95 (†) instead of 919.
- **Most of what proofs cite is out of reach from the statement.** No lane has Recall@50 above
  0.18 on `premises`. A proof cites lemmas for side goals and for steps deep inside it.
- **The sketch misses what needs unfolding.** It misses 245 of the 340 `closing` answers within
  50. Among them: `Finset.card_add_le` from `Finset.card_image₂_le` (`s + t` is
  `image₂ (· + ·) s t`), `Set.image_mul_left_Ici` from `OrderIso.image_Ici` (an order isomorphism
  applied through a coercion), `AddSubgroup.copy_eq` from `SetLike.coe_injective` (`Injective`
  applied to its arguments), and `MulHom.fst_comp_prod` from `MulHom.ext`, whose conclusion
  `f = g` matches every equation and ranks below more specific ones. Text cannot see through a
  definition. Lean's `DiscrTree`, with reducible unfolding and instances, does.

### Against ADR 0057's bars

- *Recall@10 beats the baseline by more than the 95% margin on `premises`' test split.* The
  constants lane and the sketch fused, by the target: 0.079 against 0.050 ± 0.015, a gain of
  0.029, about twice the baseline's margin. The two intervals still overlap a little, and this
  test split has been seen (above); a paired interval on a fresh draw is the better test for
  Work 2.
- *p95 at most that of `search_theorems` on MathlibQR in the same run* (271 ms, 8 queries at
  once): the part of the fused lane that runs in the database, the constants lane by the target,
  takes 18 ms p95 under the same load, and today's search fused with the sketch takes 919 ms,
  which fails the bar. The 22 ms of the constants lane and the sketch fused is that 18 ms plus the
  sketch in memory, so it does not show the bar met. Whether a conclusion lane meets it once its
  candidate query runs in Postgres, 8 at once, is not measured here; Work 2 has to show it.
- *Target, not gate: R@10 of 0.6 on `closing`.* The best here is 0.270 on the test split.

### What to build first

ADR 0057's Work 2, shaped by these numbers: conclusion keys in `statement_shapes` (the head, the
preorder keys with explicit arity, the heads of each side of an `=` or `↔`), a candidate query by
head, the matcher in Rust, fused with the constants lane. It should send the goal's target and
leave full text out. Measured here, that is Recall@10 0.050 → 0.090 on `premises` and
0.106 → 0.203 on `closing`. Its database part took 18 ms p95 against today's 914, both 8 queries
at once; what the conclusion lane costs in Postgres is for Work 2 to measure. The next gain is in Lean's own keys
(ADR 0057's Lean-side indexer), for the unfolding the sketch cannot do.

## Limits

- **What the answers miss.** The exporter leaves out private and internal names, so what a proof
  cites through an auxiliary lemma (`_proof_1`, a `match` equation, a private lemma) is not an
  answer. `closing` can count such a proof as citing one theorem.
- **What the answers include.** A proof cites lemmas for side goals no search of the main goal
  could know about: positivity, a cast, a bound found deep in the proof. Recall@10 has a ceiling
  well below 1 for any lane that sees only the statement. Goals from the middle of proofs need a
  tracer over proofs (ADR 0057).
- **One environment.** The corpus is Lean v4.36.0 with Mathlib `54500a67`. Production serves
  other environments.
- **Times.** As on MathlibQR, runner speed varies about 1.8× between runs; compare times within
  one run. The sketch's times are in memory and one query at a time; the database lanes' are 8 at
  once (Metrics).
- **Some lanes vary.** Between runs of the same code, `find_statement` moved by up to 0.012 on a
  test split and full text by up to 0.003 (its partial stage ranks an unordered 2,000 matches).
  The constants lane and the sketch gave the same numbers every run.
