# 0057: Find the lemmas and imports a proof needs

Status: proposed, 19 Dec 2026, revised the same day after review rounds 1 and 2. Touches search,
the REST API, the MCP server, the skill, the `qed` CLI and one new library step. No decision here
changes how a verdict is made, and nothing that decides a verdict, a listing or an attestation
reads what these tools write. The owner (stubbi) reviews it. Decision 4, hosted search steps,
runs Lean's elaborator on goals that agents send, inside QED's sandboxes. That is the sandbox side
of the trust boundary, so decision 4 and its pull requests also get a second reviewer: "A change
that touches the boundary gets a second reviewer" (AGENTS.md:110). Decisions 1 to 3 and 5 to 8 do
not touch the boundary.

Builds on ADR 0058 (proposed, branch `feat/library-given` at 0ad4428a, on the owner's decision of
19 Dec 2026): QED takes the pinned library image as given, and its counted kernels no longer replay
it, as ADR 0048 had them do. Library constants rest on QED's own build of the pinned sources, which
Lean's kernel checked at build time; QED's counted kernels do not check them again (ADR 0058). Also
builds on ADR 0056 (proposed, stubbi/qed#327, revised at e9a1ec87: QED checks a compiled export
against the pinned library image and the registry), ADR 0055 (accepted: the interactive lane, warm
sandboxes, the quota, the library name table), ADR 0054 (proposed: the dense lane and fusion by
rank), stubbi/qed#317 (the MathlibQR benchmark and the constants lane), the premise benchmark
(stubbi/qed#340, branch `feat/premise-eval` at 0b004173, Work 1), ADR 0025
(decision 3, reuse and privacy; decision 4, what a warm path keeps) and ADR 0018 (no long-lived
Lean process across untrusted submissions). It changes nothing that ADR 0056 decides. Entries
become public only once AGENTS.md principle 1 is amended as ADR 0056's first owner question asks.
ADR 0053 is reserved by stubbi/qed#320.

## Context

**The goal.** The owner set it on 19 Dec 2026. QED must become the backend of Left to Solve
(lefttosolve.com) and handle its traffic "and even much faster than that (say 100x)", while staying
"independent and bigger than that". QED is a global registry of Lean proofs, and Left to Solve is
its first client. Later the same day the owner wrote about agents:

> "we don't have to change the lean compiler (though let's not that!) but our ambition is to do the
> heavy lifting as efficently as possible and as useful as posisble. so ideally people work much
> more efficent with qed skills in their agent contexts because they can rely on our search of
> trusted proofs to do the heavy parts of the compilation."

> "i think that's our reason to exist basically"

**The rule.** The owner then set the rule this record follows, on 19 Dec 2026:

> "the slow step in compilation is the replacement, correct? / instead of leaving this to the
> compiler, we must have an efficient search on our registry / that means we can and must replace
> as much as possible from there / only afterwards we compile / that should speed up compilation,
> correct?"

The same day he decided that the library needs no replay: "we can trust them. no need to re verify
them", of Mathlib and Formal Conjectures. ADR 0058 records that decision. QED builds its library
images from source (ADR 0005), so Lean's kernel checked each library declaration at build time. QED
can therefore index the pinned library image as it is.

**What compiling a proof does.** Lean's elaborator turns source into terms. It resolves names, fills
in implicit arguments, instances, coercions and universe levels, and runs tactics. The kernel then
checks the terms. The replacement the owner names is the step where a proof's text becomes the
exact library theorems it uses. A proof that names its lemmas (`exact Nat.Prime.two_le hp`) leaves
Lean only the lookup of those names. A proof that leaves the choice to a search tactic, such as
`exact?`, `apply?`, `rw?`, `aesop` or `simp` without a lemma list, makes Lean search the imported
library at every compile. On its first use in a process, `exact?` builds, lazily, a discrimination
tree over the conclusions of every imported theorem, looks the goal up in it and tries the
candidates. What it finds depends on what the file imports.

**What QED has measured.**

- On the measured Formal Conjectures pair, "Lean's own work on this pair is the elaboration of the
  proof, 1.1 s natively and 1.25 s under gVisor, and each counted kernel's check of the run's
  declarations, 0.02 to 0.2 s. Everything else is import." The pair imports the same library in six
  to eight steps (ADR 0055, "Context").
- An import of most of Mathlib takes 15 to 30 s in one process with one library directory
  (ADR 0048, "Consequences", in an estimate built from its measurements).
- ADR 0055 measured the import of the seven Mathlib modules that pair imports against all of
  Mathlib, on GitHub's 4-vCPU runners:

| | Seven modules | `import Mathlib` |
| --- | ---: | ---: |
| Import, warm page cache, runc | 1.08 s | 3.55 s |
| Import, warm page cache, runsc | 2.35 s | 8.84 s |
| Import, cold page cache, runc | 8.67 s | 33.7 s |
| A waiting `lean` process under runsc, host memory | 132 MB | 312 MB |
| A busy library sandbox, peak RSS | 2.5 GB | 7.9 GB |

QED has not measured how much of an agent's compile goes to search tactics, or how much less an
agent compiles when it names its lemmas. Work 5 measures that. The brief for this record cites a
Lean FRO talk of April 2026, as reported, for a 48% cut in the memory of `import Mathlib` under
Lean's module system. QED has not seen that measurement and uses it in no bar.

**What QED offers agents today.**

- `search_theorems` finds listed theorems by name, words and the constants a statement names. On
  MathlibQR's 388 queries whose answer QED lists, #317's constants lane raised R@10 from 0.124 to
  0.332 (0.133 to 0.337 on the test split), and from 0.221 to 0.628 for queries written as Lean
  statements (`docs/research/search-evaluation.md`).
- `find_statement` finds a statement by hash, and candidates by shape.
- Both cover the registry's listings only, the results QED verified. Production does not list
  Mathlib, so neither finds a Mathlib lemma. The benchmark borrows a corpus of Lean v4.36.0 with
  Mathlib, 450,222 declarations.
- Neither takes a goal with its hypotheses, says whether a theorem's conclusion fits a goal, answers
  within one environment, or says what to import.
- The library image of `v4.33.1-fc-9097e2f9` holds 10,877 modules and 612,940 constants
  (ADR 0048). QED stores, per replay root, the list of modules it covers
  (`migrations/0415_library_replays.sql`), and no map from names to modules, no module edges and
  no types. ADR 0055's name table, which would hold the first two, is its Work 5 and has not
  shipped.

**Search times today.** Median and p95 on the eval runner, run 50480527776
(`docs/research/search-evaluation.md`):

| Call | Full text | Full text and constants |
| --- | ---: | ---: |
| search, MathlibQR queries | 80 / 148 ms | 133 / 254 ms |
| search, Lean statements as text | 239 / 558 ms | 444 / 830 ms |
| `find_statement` | 791 / 1,017 ms | 908 / 1,222 ms |

**Prior work.** Loogle finds Mathlib lemmas by the constants they name, by parts of their names and
by patterns such as `_ * (_ ^ _)` or `⊢ tsum _ = _ * tsum _`, which it matches up to instantiation.
Lean's `exact?` and `apply?` do the same for a goal, inside a compile. Both work in one Lean process
that has imported one Mathlib. Neither knows what QED verified, which environment a client compiles
in, or what a proof needs to import.

## Decision

### 1. The order of work: search, name, import, then compile

The owner's rule sets the order. The skill states it as the rule for agents:

1. **Work in a QED environment**, such as `v4.33.1-fc-9097e2f9`, with that environment's Lean
   release and packages, unchanged. ADR 0056 requires it: a submission whose library constants have
   other types is refused as an environment mismatch.
2. **Search QED first.** For each goal, the agent sends QED the goal as Lean prints it (hypotheses,
   then `⊢` and the target), or a statement, with words if it likes (`find_lemmas`, decision 5). QED
   returns theorems that fit, ranked, from the environment's pinned library image and from registry
   entries the agent can compile against (decision 2). Each has its exact name, full signature,
   declaring module, environment, its basis (`given` for a library constant of an image ADR 0058
   takes as given, `verified` for what QED's kernels checked), and how it fits: `closes`,
   `advances`, `rewrites` or `mentions`.
3. **Name the exact lemmas.** The agent writes steps that name those theorems: `exact`, `apply`,
   `refine` and `rw [...]` with names, and `simp only [...]` in place of bare `simp`. It keeps
   `exact?`, `apply?`, `rw?` and `aesop` out of the proof. Decision procedures that do not search
   the library, such as `ring`, `omega`, `linarith`, `norm_num`, `positivity` and `decide`, stay.
   - A step that names its lemma elaborates without a search. A search tactic searches again at
     every compile.
   - Under minimal imports (step 4) a search tactic sees fewer lemmas, so a proof that relied on
     `simp`'s default set can stop compiling. `simp?` prints the `simp only [...]` to keep.
   - Each named lemma is a use QED records (`declarations.uses`), which the ranking reads.
4. **Import only what the named lemmas need.** The agent asks `find_imports` for the import lines
   of every name the proof cites, and puts them in place of `import Mathlib`. On an error that names
   what is missing, it asks again with the error. On any other failure after minimal imports, it
   compiles with the statement's own header or `import Mathlib` (decision 3).
5. **Only then compile.** Lean's work that remains is the elaboration of named terms: it looks up
   the names, fills in implicit arguments by unification, synthesizes instances and inserts
   coercions and numerals. None of that searches the library for a lemma. The measured pair's whole
   elaboration took 1.1 s.
6. **Submit through the check-only path.** Once ADR 0056's intake takes compiled proofs in the
   environment, the agent sends the export: `qed push --check`, or `push_native_draft` with kind
   `export`. Until then QED answers that kind with `export_checks_off` (ADR 0056 decision 1, until
   its Work 10), and the agent sends the source to the compile path with `qed push`. Either way
   QED's counted kernels give the verdict.

QED's check does not depend on the order. QED checks whatever it receives and never refuses a proof
for the tactics it used.

An agent without a local Lean environment sends source to the compile path (ADR 0056 decision 9,
ADR 0055's interactive tier), which returns Lean's messages. It can put `exact?` in that source and
read Lean's "Try this" in the messages. Decision 4 would serve that agent in fewer round trips, and
the owner chose not to build it now.

### 2. Lemma search from goal states

**Input.** A goal as text, at most 20,000 bytes, the limit `find_statement` has: the hypotheses one
a line (`h : p.Prime`), then `⊢` and the target, as Lean prints them in an "unsolved goals" error or
the infoview. A statement or words also work. QED reads the goal with a new term parser (Work 4):
Lean's printed notation, short names, field notation and binders, into the key scheme below. It
caps the depth of the tree it builds at `MAX_DEPTH`, 400, the bound `read/statement.rs` has, and
counts each operand of an infix chain such as `a ^ a ^ … ^ a` as a level. It reads chains with a
loop and an explicit stack, never by recursion, and a deeper goal answers `goal.parsed: false`.
Without that cap, a 20,000-byte goal could nest about 10,000 levels with no bracket and overflow
qed-web's stack. Today's statement parser is already safe: it recurses only per bracket group,
under 400 levels, and reads infix chains iteratively.
`find_statement`'s parser gives a normalized string, and the eval's `sugar.rs` reads only full
names without notation, so neither serves here. Short names resolve against the environment's
names by their last parts, as the constants lane resolves `Prime` to `Nat.Prime`. The hypotheses
give the goal's variables their types, so `p.Prime` with `p : ℕ` reads as `Nat.Prime p`. A name
that resolves to several constants, or to none, becomes a wildcard. A goal in Lean's term form,
written on the client by a `qed goal` command, waits until measurement shows that text loses recall
(Work 7).

**The key scheme.** A statement's conclusion is what is left of its type once its `∀` binders and
hypotheses are stripped. Its head symbol is the constant at its head (`LE.le` for
`∀ {p : ℕ}, Nat.Prime p → 2 ≤ p`). Its key path is the conclusion in preorder, close to how Lean's
`DiscrTree` keys a lemma for `exact?`: one key for each constant with its number of explicit
arguments, a wildcard for each bound variable of a theorem and for each application of one (`f x`
with `f` bound is one wildcard, as Lean's `DiscrTree` keys it), a local key for each variable of the
goal, and literals as themselves. Instance and implicit arguments are left out (Lean keeps implicit
arguments that are types; printed text does not show them). `≥`, `>` and `≠` are read as Lean's
reducible unfolding reads them, on both sides of a match: `a ≥ b` as `b ≤ a`, `a > b` as `b < a`,
`a ≠ b` as `¬(a = b)`. For an `=` or an `↔`, each side has a head symbol and a key path too.

**What QED indexes,** for each declaration it can offer. Library rows are keyed by the pinned
image's digest, the one ADR 0056 decision 6 records for an entry and ADR 0058's
`library_basis::GIVEN` names, and are built again for an image with a new digest. Registry rows are
keyed by environment.

- the name, kind, declaring module, and type, with the signature as Lean prints it;
- the head symbol and key path of the conclusion, and of each side of an `=` or `↔`;
- the constants of the statement, of its conclusion and of each side;
- the number of explicit hypotheses, which `apply` leaves as new goals;
- the axioms its closure rests on;
- its basis: for a library constant, its image's basis under ADR 0058 decision 1 (`given`, or
  `replayed` for an image QED still replays), with the image digest; `verified` for a registry
  entry or a listed theorem, which QED's counted kernels checked;
- how many public proofs in the environment use it: for the library, from the constants each
  library proof cites, which the indexer writes as names; for registry rows, from `uses`. Private
  entries never add to the count;
- for library constants: whether Lean registers it as an instance (with its class and priority), as
  a `simp` lemma, or as deprecated (with its replacement), which the export does not carry.

For each image digest it also keeps the module graph: every module of the image with its direct
imports.

**Where the data comes from.**

- **The pinned library image**, read once per image digest by the indexer (Work 2), the first
  step QED builds. Today QED's search covers registry listings only. Under ADR 0058 the indexer
  reads the image as it is, with no replay. It runs a QED program in Lean in step sandboxes under
  the existing path, with the pinned image and no submitted input. It splits the image's modules
  into as many steps as keep each step within the 1,800 s step limit, its output under the 4 GiB
  cap (`docs/operations.md`) and its memory under the step's limit. Lean computes the keys from
  the elaborated types, by the scheme above and with Lean's own reducible unfolding. Per module it
  writes the module's imports, its declarations' rows as listed above (types and signatures, and
  the names each proof cites, never values), and the tactic and notation syntax the module
  declares. The keys are suggestions: the worker stores the output as search data through a
  bounded reader, at most 1 MiB a line and 64 MiB a module (chosen here). No verdict, listing or
  attestation reads it, and a wrong row costs an agent a compile. Size, an estimate until Work 2
  measures it: 1 to 2.5 KB a constant, so 0.6 to 1.5 GB for the image's 612,940 constants and
  10,877 modules. A closure export with values would not fit the cap: Fermat's Last Theorem's
  611,659 declarations exported to 37.8 GB (`docs/sources.md`).
- **Listed theorems**, those whose status is `verified` or `conditional` and whose statement has
  at most 20,000 bytes, from `declarations.type_text`, keyed by the parser of Work 4 beside the
  constants in `statement_shapes`, as the constants are computed today.
- **ADR 0056 entries**, from their printed statements, the same way, once ADR 0056's Work 5
  records them.

ADR 0056 decision 2 and its Work 2 build ADR 0055's library name table under the image's digest,
in place of the sealed replay's key, and ship it. `find_imports` reads that table once it ships,
and the indexer's module graph until then.

The one-database rule holds: the index lives in Postgres. A trie in qed-web's memory is added only
if Work 4's times miss the target the owner chose (decision 2, "Latency").

**Left out of the index.**

- Auxiliary declarations (`qed_core::listing::auxiliary`) and `_private` names, which a proof
  cannot name.
- Every constant whose axioms include `sorryAx`. Formal Conjectures states open problems as
  theorems proved by `sorry`. Their statements would match goals well, and ADR 0056 refuses a
  submission that rests on one.
- By default, every constant whose axioms go beyond `propext`, `Classical.choice` and
  `Quot.sound`. ADR 0056 decision 4 refuses those on its path. The compile path lists such a result
  as `conditional` (`skill/qed/SKILL.md`). `axioms: "any"` shows them, marked.
- Entries that no longer count: an entry that its environment's current profile has not accepted,
  or that an active defect record affects (ADR 0056 decision 6).
- Entries the requester cannot compile against (below).
- Deprecated library constants rank last and name their replacement.

**Entries.** Lean names repeat across entries: every Left to Solve solution is `OMA.solution`
(ADR 0056 decision 6). So an entry is cited by its `entry_sha256`, its namespace and its registry
module, by hash and by the Lean module name the registry module records. To use an entry, an agent
needs its source in its own project under that module name. `find_lemmas` therefore offers an
entry only when the requester can fetch its source: the requester's own entries, and public entries
whose source QED shows under ADR 0056 decision 7. Under that decision's recommendation, a public
page shows the source only after a compile run of QED's that built that exact source. The item then
carries `source_url`.

**Matching.** Two candidate queries run in the requested environment. For `closes` and `advances`,
the candidates are the declarations whose conclusion has the target's head symbol and whose
conclusion constants all occur in the target. For `rewrites`, they are the declarations whose
conclusion is an `=` or an `↔` with a side that has the head symbol of a subterm of the target and
whose constants all occur in that subterm, for up to 64 subterms (chosen here). A theorem, or one
side of it, can match a term up to instantiation only then, since instantiation replaces variables
and keeps constants. Each query takes at most 2,000 candidates, those with the rarest constants
first, as `constants::Resolved::rare` caps the constants lane (a cap chosen here). Only statements
of at most 20,000 bytes are keyed or fetched, the limit a query has (`crates/qed-web/src/api.rs`),
so a longer statement is never a candidate. Today's structural lane has the same gap: it fetches up
to 250 statements with no bound on their length. A separate pull request, the size bound on
candidates, closes it for today's search. QED then matches each candidate's key path, or its side's,
against the target's or the subterm's: a wildcard of the theorem matches any subterm, a wildcard of
the goal matches anything, and a constant matches the same constant with the same number of
arguments. Lean accepts no step without such a match, and a match does not make Lean accept it: the
keys leave out instances, implicit arguments and whether a variable occurs twice. Lean decides at
the agent's compile.

**Fit and ranking.**

| `fit` | Meaning | `step` |
| --- | --- | --- |
| `closes` | The conclusion matches the target, and each explicit hypothesis matches a hypothesis of the goal | `exact name _ h₁ …`, with the goal's hypothesis for each explicit hypothesis and `_` for each other explicit argument |
| `advances` | The conclusion matches the target; `new_goals` hypotheses are left to prove | `apply name` |
| `rewrites` | One side of its `=` or `↔` matches a subterm of the target | `rw [name]` or `rw [← name]` |
| `mentions` | It names the target's rarest constants and does not match | none |

Items come in the order of that table. Within a class, fewer new goals come first, then more keys
matched that are not wildcards (a more specific lemma first), then the fused rank of the text lanes
for the goal and `query` (words and constants today, the dense lane once its gate passes, fused by
reciprocal rank as ADR 0054 decision 4 has it), then the use count. The owner chose on 19 Dec 2026
that the text lanes join the default ranking only if the fused call beats the matcher alone on Work
4's paired interval, and that #340's constants lane fused with the conclusion match becomes the
default if #340 shows it keeps recall. Results with the same `statement_sha256` collapse into one
item that names the others; a library constant leads it. At most 3 items come from one namespace
(chosen here), so an account cannot fill the list with wrappers of library lemmas. Every item with a
`step` carries `checked: "none"` and the note "Lean has not checked this step." Odds that a step
closes the goal would need outcomes that QED does not record (decision 7), so the first version
gives a class and a rank.

**Privacy.** ADR 0025 decision 3 and ADR 0056 decision 6 apply. A request sees the environment's
library, its public theorems and its public entries, and with a token also its owner's private
entries.

- Shared data is built from public rows only. `web_search_constants`, which resolves names and
  weighs rarity, already counts listed public theorems only (migration 0439) and stays that way.
  The use count is public too.
- The requester's private names resolve in a lookup of their own, keyed by owner, after the public
  one. Another owner's private name resolves like a name that does not exist, so `goal.constants`
  and every answer are the same as for an unknown name.
- Visibility is filtered at query time, as today's search filters it. Every query joins
  `theorems` and keeps a row only when `t.status` is a listed status and `t.visibility` is
  `'public'` (`read/search.rs`, `push_filters`), or when it is the requester's own, by `owner_id`.
  Entries are filtered the same way by their own visibility. A withdrawal or a change of a
  project's visibility then counts from the next query, and no copy of visibility has to follow
  it. No partial index on visibility is added, and `statement_shapes` gets no visibility column.
  Another owner's private rows are never returned, counted or ranked. Their rows in a shared index
  can change a query's time, as they can in today's search. The dense lane covers public rows
  only.
- QED does not store the goals it receives. Metrics record a request's size, each lane's time and
  the result counts, never its text.

**Load.** Both tools run on the qed-web and Postgres that serve pages and intake, so each request
is bounded:

- a Postgres pool of their own, 4 connections in each qed-web process (chosen here), so that they
  never take the connections of qed-web's main pool (`crates/qed-web/src/main.rs`), which serve
  pages and intake. The main pool shrinks from 16 to 12, so a process still holds 16. The
  `qed_web` role's limit of 48, 3 pods of 16 for a rolling update (stubbi/cloud
  `deploy/apps/qed/db.yaml`), then still holds, and Postgres' budget does not change. Work 4
  measures page p95 with the find pool full, on the database's 1-CPU primary. Raising the role's
  limit and `max_connections` in stubbi/cloud is the fallback. A request that waits more than 1 s
  (chosen here) for a connection answers `busy`;
- one deadline of 2 s for each request, covering both candidate queries and the ranking (chosen
  here). Each query's statement timeout is what is left of it. A request that reaches it ends with
  `timeout` and a next step: a shorter goal, or `query` with fewer common words;
- a rate limit per token and per client address, an IPv6 address counted by its /64, beside the
  existing 300 MCP requests a minute (`docs/mcp.md`): 60 calls a minute of `find_lemmas` and
  `find_imports` together (chosen here). The limiter counts in each qed-web process
  (`crates/qed-web/src/ratelimit.rs`), so two processes allow twice as much. Each process also
  allows one request in flight per address and per token, so that one address cannot fill a
  pool;
- the input caps of decision 5, and the candidate cap above.

**Latency.** The target comes from measurements. Today's search takes 133 ms at p50 and 254 ms at
p95 on MathlibQR, and 444 and 830 ms on Lean statements as text, with the constants lane (eval
runner, run 50480527776). The conclusion matcher's own times are measured in Work 1. Work 4's gate
bounds the matcher alone, and the fused call at today's p95 plus a stated overhead, within one run,
since the runner's speed varies between runs. In production the same two bounds apply to the lanes'
times that metrics record per request. The owner chose these two bounds, in the eval and in
production, on 19 Dec 2026.

### 3. Minimal imports

`find_imports` takes the names a proof cites, the tactics and notation it uses and `base`, the
modules the file imports in any case (the module of the statement it proves, or a challenge's
header). It answers from the indexer's module graph and names (Work 2), and later from ADR 0055's
name table once that ships:

1. Each name resolves to the modules that declare it, or to an entry and its registry module
   (decision 2). Names and the modules in `base` resolve in the public scope and the requester's
   own, as decision 2's privacy rules say. Another owner's private registry module answers as a
   module that does not exist.
2. Each tactic and each notation token (`∑`, `∫`, `‖`) resolves to the module that declares its
   syntax, from the indexer's parser tables. Lean's own need no import.
3. The answer holds one declaring module for each name, the syntax modules and `base`, less every
   module that another member already imports, directly or through others. For a name that one
   module declares, there is no choice: a file that names a constant must import its module or a
   module that imports it. When every name has one declaring module, the answer's closure is the
   least possible, the union of those modules' closures, and no line can be dropped. For a name
   that several modules declare, QED takes a declaring module already in the closure of the others
   if there is one, else the one with the smallest closure. That choice is greedy and can miss the
   least closure. The answer says when it made one.

The answer gives the import lines, the module count and `.olean` bytes of the answer's closure
beside those of the environment's whole library, each name with its module, and for entries their
`entry_sha256`, namespace and registry module, which ADR 0056's `imports` field takes.

**What it cannot know.**

- **Instances.** Those the statement needs are in its module's closure. An instance that links a
  lemma's class to the goal's type may sit elsewhere, and the compile then fails with
  `failed to synthesize C T`. The agent sends that error as `missing`, and QED answers with the
  modules that declare an instance of `C` whose key matches `C T`, from the indexer's instance rows.
  Work 3 ships before Work 4's capped parser, so until then QED reads only the class `C` and
  answers with the modules that declare any instance of `C`, smallest closure first. It never
  parses `T` without the cap.
- **Tactic extensions and lemma sets.** `norm_num` and `positivity` extensions, `simp` sets and
  `gcongr` lemmas live in modules too. A missing one fails with "norm_num failed", "positivity
  failed" or "simp made no progress", which names nothing to look up. The answer cannot cover it.
  The workflow's fallback is the statement's own header or `import Mathlib` (decision 1, step 4).

**What it saves.** The Context's measurements: for the measured pair's seven modules, import takes
under a third of the time `import Mathlib` takes, and a busy process peaks at 2.5 GB instead of
7.9 GB. The saving shrinks when `base` already imports most of Mathlib. Work 3 measures it on Left
to Solve's proofs, and Work 5 measures what agents gain.

**A trade-off with ADR 0056's pools.** ADR 0056 decision 5 keeps a pool of kernel slots per import
set, and a generic pool for submissions whose set has none. Minimal headers import less and differ
more, so fewer submissions find a pool for their exact set. Work 3 counts the distinct sets on its
sample for ADR 0056's choice of pools.

A wrong answer costs the agent a compile. It cannot change a verdict: QED's check reads the header
the submission names.

### 4. Hosted search steps (not now, with the second reviewer)

QED would run `exact?` or `apply?` for an agent's goal in a ready build sandbox of ADR 0055 decision
2 and return the steps that Lean's elaborator accepted there. The owner chose not now on 19 Dec
2026. An agent without local Lean can already put `exact?` in a source on the compile path and read
Lean's "Try this" (decision 1). If it is built, these conditions hold, and the second reviewer reads
its design and pull requests.

- **Input.** `environment`; `imports`, library modules only, since a sandbox imports compiled
  modules and registry entries are exports; and the goal as one `example` whose hypotheses are its
  binders. Intake writes the proof itself and refuses any other command, such as `macro`, `syntax`,
  `elab`, `initialize`, `#eval` or `set_option`, and a goal that holds a `by` block, `run_tac` or
  `by_elab`. That filter does not keep the agent's code out: a term can carry meta-code through
  such syntax, and the library may offer other ways in. So a request runs as submitted code, as a
  build's source does, in one sandbox per request, used once, under ADR 0055 decisions 2 and 3 as
  they stand, with no network and outputs through the attach stream. Lean's elaborator and runtime
  are not memory safe either, which the same sandbox covers.
- **Limits.** 30 s of CPU and 60 s of wall time (chosen here), so meta-code that sleeps cannot hold
  a sandbox at no CPU. A memory request equal to its limit: 10 GiB, above the 7.9 GB that a busy
  sandbox with all of Mathlib reached (ADR 0055). A request that reaches any limit ends with the
  error `try_steps_limit`. It never falls back to the existing path, whose step limit is 1,800 s.
- **Capacity.** Checks come first. `try_steps` has a pool of its own, with pods made for it with the
  10 GiB request, inside the `qed-verify` quota: at most 2 at once in the cluster at first (chosen
  here), whatever the number of accounts. The cap is a set of lease rows in Postgres. A request
  takes a row before it leases a pod and deletes it when the pod is deleted. Each row expires 90 s
  after it was taken (the 60 s wall limit and a margin, chosen here), so a worker that dies leaks no
  room; a worker that finds an expired row deletes its pod. A share of the build pool would not
  hold: ADR 0055 decision 1's reserved room defaults to 0, and a ready sandbox's memory request is
  fixed when its pod is made. `try_steps` queues below ADR 0056's checks and the /learn course and
  is charged in CPU seconds from a bucket per account that checks do not share. Without these, a few
  accounts with 4 requests each that import all of Mathlib would fill the quota's 81Gi and its 18 or
  so free pods (ADR 0055 decision 8), and every check would wait.
- **Lifecycle.** A request is not a run: no verifications row, no `run_steps`, no stored log, no
  attestation, no ADR 0053 journal. The lease is fenced by a request id. The worker reads the
  output frames and discards standard error. Kubelet's pod log, which can hold Lean's messages,
  goes with the pod, which the worker deletes when the request ends.
- **Output.** Each step with its tactic text, whether it closes the goal, the goals it leaves, the
  axioms the closed `example` rests on as Lean reports them, and the environment, import set and
  Lean version it was tried in, marked `checked: "elaborator"`. Lean's search sees every imported
  theorem, Formal Conjectures' `sorry` proofs included. So steps whose axioms include `sorryAx` are
  always dropped, whatever `axioms` says, and steps whose axioms go beyond the three standard ones
  are dropped by default, as decision 2 drops them. These fields come from a sandbox where the
  agent's code runs, so that code can forge any of them, `closes` included. They go only to the
  agent that sent the goal. A step is a suggestion. The verdict comes only from ADR 0056's check or
  the full pipeline. Nothing is stored or reused across requests.
- **Warm state.** The index `exact?` builds on first use may be built before the lease on four
  conditions: the trusted entrypoint builds it from the pinned library image before it reads
  standard input; it stays in the slot's own memory; it is never written out, persisted or
  restored; and its memory is in the pool's request. Otherwise each request builds it.
- **Cost.** A pod (0.3 s in ADR 0055's model), the import (2.2 s of runner CPU for the pair's seven
  modules, 8.6 s for all of Mathlib, about 1.7 times that on cpx52), the build of `exact?`'s index
  (not measured) and the search, up to 30 s. About 4 to 45 s of cpx52 CPU per request.

### 5. The skill and MCP surface

Each tool reaches the MCP server, the REST API with the same JSON, the OpenAPI document,
`connect.md` and `skill/qed/SKILL.md` in the same change (AGENTS.md, "For agents"). `find_imports`
and `find_lemmas` ship off, behind the setting `QED_FIND_ENVIRONMENTS`, as ADR 0056 ships its path
behind `QED_EXPORT_CHECKS`. The setting names the environments the two tools answer for, and names
none until a tool's eval bar passes (decision 6). A missed production bar takes the environment out
of the setting again. In the change that adds a tool, the skill names it in its table of tools
only, with the setting.

| Tool | REST | Title | `readOnlyHint` | Token |
| --- | --- | --- | --- | --- |
| `find_lemmas` | `POST /api/v1/lemmas/find` | Find lemmas for a goal | true | Optional; adds the owner's private entries |
| `find_imports` | `POST /api/v1/imports/find` | Find the imports a proof needs | true | Optional; adds the owner's private entries |
| `try_steps` (decision 4, only if built) | `POST /api/v1/steps/try` | Try exact? and apply? on a goal | true | Required; charged to its own CPU bucket |

**`find_lemmas`.** Description: "Theorems that fit a Lean goal in one environment, from its pinned
library, which QED takes as given, and from results QED's kernels verified that you can compile
against. Each comes with its exact name, signature and module, its basis (given or verified), how
it fits the goal (closes, advances, rewrites or mentions it) and a step to try. Use it before you
compile, in place of tactics that search the library. Lean has not checked the steps."

- Input: `environment` (required, such as `v4.33.1-fc-9097e2f9`); `goal` (required, at most 20,000
  bytes: hypotheses one a line and `⊢` with the target, or a statement; of several goals the first
  is read); `query` (optional words, at most 300 characters); `fit` (optional, a subset of the four
  classes); `axioms` (`standard` by default, or `any`); `limit` (1 to 50, default 20).
- Output: `answer`, one sentence; `goal`, how QED read it (`parsed`, `target`, `head`, `constants`,
  `hypotheses`, `goals_seen`); `items`, each with `name`, `kind`, `signature`, `module`,
  `environment`, `source` (`library`, `entry` or `theorem`), `basis` (for `library`, `given` or
  `replayed` under ADR 0058, with `image_digest`; `verified` for `entry` and `theorem`, with
  `status`, `verification.id` and `finished_at`), for an entry `entry_sha256`, `namespace`,
  `registry_module` and `source_url`, `fit`, `new_goals`, `step`, `checked: "none"`, `note`,
  `lanes` (which lanes found it), `axioms`, `deprecated` (null or the replacement),
  `same_statement` (collapsed items); `next`.

**`find_imports`.** Description: "The fewest import lines that bring the given Lean names, tactics
and notation into scope in one environment, with each name's module. Use it before you compile, in
place of import Mathlib, and again with the error when Lean reports an unknown identifier or fails
to synthesize an instance."

- Input: `environment` (required); `names` (1 to 256 full Lean names, each at most 1,000
  characters); `tactics` (at most 64 tactic names, each at most 100 characters); `notation` (at
  most 64 tokens, each at most 16 characters); `base` (at most 64 module names, each at most 1,000
  characters); `missing` (optional, one Lean error as printed, at most 4,000 bytes:
  `unknown identifier 'x'`, `unknown constant 'x'` or `failed to synthesize C T`). The caps are
  chosen here.
- Output: `answer`; `imports` (module names); `header` (the import lines as text); `closure`
  (`modules` and `olean_bytes`) and `library` (the same for the whole library); `resolved` (each
  name with its module, or its entry's `entry_sha256`, namespace and registry module); `choices`
  (names that several modules declare, and the module taken); `unresolved` (each name with
  `did_you_mean`); `instances` (for a `missing` instance, the modules that declare a matching
  instance); `next`.

**`try_steps`.** Only if decision 4 is built. Input: `environment`, `imports`, `goal` (one
`example`), `tactics` (a subset of `exact?` and `apply?`), `axioms`, `limit`. Output: `steps`
(each with `tactic`, `closes`, `goals`, `axioms`, `elapsed_ms`), `tried_in` (environment, imports,
Lean version), `checked: "elaborator"`, `answer` ("Lean's elaborator accepted these steps for this
goal in QED's sandbox. They are suggestions. A verdict comes only from a check of your compiled
proof.").

**Errors.** As today: a code, a message and `next`. An environment QED does not serve answers
`unknown_environment` with the served ones in `next`, as `POST /api/v1/modules/find` does. A goal
QED cannot read answers with `goal.parsed: false` and an `answer` that says what to fix. Input over
a cap answers `bad_request`, a refused rate answers `rate_limited`, a full pool answers `busy`, and
a request past its deadline answers `timeout`. An environment the setting does not name answers
`find_off`, with `search_theorems` and `find_statement` in `next`.

**Existing tools.** `search_theorems`'s description gains "For a goal in a proof you are writing,
call find_lemmas." The MCP `instructions` gain the workflow in two sentences. `push_native_draft`
takes ADR 0056's export kind under that ADR's Work 7. No description names another search tool
(AGENTS.md, Rules).

**The skill.** A first version of the rule ships now, before any tool of this record, as its own
docs pull request. It uses today's tools, `search_theorems` and `find_statement`, and says that
QED's search covers registry listings now and library lemmas once the index ships. Works 3 and 4
then replace its search and import steps, each only after its eval bar passes and the setting
names the environment. The `description` in SKILL.md's front matter adds: "Search QED before you
compile: it finds the lemmas that fit a goal and the imports a proof needs." The section reads,
once both have passed:

```markdown
## Search first, compile last

QED's rule: find the lemmas in QED's registry, name them in the proof, import only what they need,
and only then compile.

1. Work in a QED environment, such as `v4.33.1-fc-9097e2f9`, with its Lean release and packages.
   `find_lemmas` and `find_imports` answer for one environment.
2. Before you compile, call `find_lemmas` for each goal with `environment` and `goal`: the goal as
   Lean prints it, hypotheses and then `⊢`. Add `query` with a few words when the goal says little.
3. Read `fit`. `closes`: try its `step`. `advances`: `apply` it and prove its `new_goals`.
   `rewrites`: `rw [name]` or `rw [← name]`. `mentions`: read the signature first. Lean has not
   checked any `step`. `basis` says what a result rests on. `given`: a library constant, from
   QED's build of the pinned sources, which Lean's kernel checked at build time; QED's counted
   kernels did not check it again. `verified`: a result QED's counted kernels checked.
4. Name your lemmas: `exact`, `apply`, `refine` and `rw [...]` with names, and `simp only [...]` in
   place of bare `simp`. Keep `exact?`, `apply?`, `rw?` and `aesop` out of the proof. `ring`,
   `omega`, `linarith`, `norm_num` and `positivity` are fine. `simp?` prints the `simp only [...]`
   to keep.
5. Call `find_imports` with every name the proof cites, the tactics and notation it uses, and the
   statement's module as `base`. Put its `header` at the top of the file in place of
   `import Mathlib`.
6. Only now compile. If Lean reports an unknown identifier or fails to synthesize an instance, call
   `find_imports` again with the error as `missing`. If a tactic such as `norm_num`, `positivity`
   or `simp` fails only with the shorter header, compile with the statement's header or
   `import Mathlib` instead.
7. Submit with `qed push --check`, which sends the compiled proof. If QED answers
   `export_checks_off`, it does not take compiled proofs in that environment yet: send the source
   with `qed push`, and QED compiles it. The verdict comes from QED's kernels. What `find_lemmas`
   and `find_imports` return is never a verdict.
8. A compiled proof that uses `native_decide` or declares an axiom is refused. On the compile path
   such a proof is listed as `conditional`, with the axiom named.
```

### 6. Measuring it

**Retrieval: Work 1.** The premise benchmark, stubbi/qed#340 (branch `feat/premise-eval` at
0b004173), built for this record, is Work 1. Its body reports no numbers yet, and this record cites
none from it. Its numbers become the baseline. Its rules are this record's rules:

- `premises`: 1,000 Mathlib theorems drawn by the SHA-256 of their names, from each area of
  Mathlib in proportion to its size and at least 5 from each, the tooling areas (`Deprecated`,
  `Lean`, `Mathport`, `Tactic`, `Testing`, `Util`) left out. A theorem's answers are the theorems
  its proof cites: the constants of its proof that its type does not name, kept when QED lists
  them, less instances, less the theorem's own module, less the 50 theorems that proofs across the
  corpus cite most. A theorem whose proof cites none of them is left out, and so is a restatement,
  one with an answer whose statement is its own.
- `closing`: 300 theorems whose proof cites one theorem and no other. That theorem is the answer.
- Results leave out the theorem and its whole module, as if the theorem were new. Answers leave
  out the module too, so no answer is one results cannot hold.
- The corpus is loaded without the proofs of the theorems asked about, so the use counts that
  ranking reads do not count their citations.
- Queries are signatures: the signature as Lean prints it with notation, with and without the
  name, and what follows its colon. Work 4 adds a goal style: the signature's binders as
  hypotheses, one a line, then `⊢` and the target, as Lean prints the goal before the first step.
  The conclusion matcher reads the statement as a term.
- Metrics: Recall@1, @10 and @50, any@10, all@10, MRR, p50 and p95, for full text alone, the
  constants lane alone, today's search, `find_statement`, the conclusion matcher, today's search
  fused with it, and the constants lane alone fused with it.

Goals in the middle of a proof, as Lean prints them, need traced proofs. Work 5 traces the Left to
Solve proofs of its problem set and reports Recall@10 on their goals, with the theorems each step
cites as answers.

**Agents: Work 5.** A benchmark of whole proofs.

- **Problem set.** The owner chose on 19 Dec 2026: 200 Left to Solve pairs in `v4.33.1-fc-9097e2f9`,
  drawn by hash from those QED verified, from pull requests opened after the training cutoff of the
  model under test, in strata by proof length and import count, and 50 more as a dev slice for the
  tool texts. Each has a verified proof, so it can be solved. The pairs' Lean files are Apache-2.0,
  credited to the solver each proof header names (`docs/sources.md`).
- **No leaked answers.** Arm B searches an index that leaves out the 250 pairs' solutions, every
  entry whose `statement_sha256` equals a problem's target statement, and every entry from the
  same Left to Solve problem's pull requests. Neither arm has web access or a copy of Left to
  Solve's repository. The benchmark's database withholds the 250 solutions' proofs, as #340's
  `withhold` does, so use counts and `web_search_constants` do not count them. The harness checks
  before each run that the index returns none of the left out entries.
- **Arms.** A: the agent with Lean and the environment, without QED's tools. B: A with the skill,
  `find_lemmas` and `find_imports`. If decision 4 is built: an arm without local Lean, which sends
  source to the compile path, with and without `try_steps`.
- **Rules.** The same model and prompt in every arm, apart from the skill. Per problem: one attempt,
  at most 20 minutes, 1 million tokens in and out together, and 40 compiles (caps chosen here). The
  owner chose on 19 Dec 2026 Claude Opus 5.5 at up to 1 million tokens per problem, one full run at
  Work 5, and another only when a step claims a gain. Two arms of 200 at the cap use at most 400
  million tokens. At Anthropic's prices for Claude Opus 5.5 on 19 Dec 2026 ($4 per million input
  tokens, $20 per million output tokens), that is at most $8,000 if every token were output, and
  $2,240 if 90% were input read without the prompt cache.
- **Measures.** Solve rate: a pass on ADR 0056's check, or on the compile path until that ships.
  Per problem: wall time, tokens in and out, local compile CPU seconds, compiles, QED calls and
  their server time.
- **Comparison.** Solve rates are compared problem by problem. The 95% interval of B's rate minus
  A's comes from the paired counts (McNemar's test, with the Newcombe interval for paired
  proportions). At 200 problems a solve rate's own 95% margin is about 7 points. Efficiency is
  compared only on problems both arms solve: for each, the ratio of B's compile CPU seconds plus
  QED's server seconds to A's compile CPU seconds, with the median ratio's 95% interval by
  bootstrap over problems. Tokens are reported the same way, with no bar.

**Bars.** A tool's workflow text joins the skill, and `QED_FIND_ENVIRONMENTS` names the
environment, only after the tool's eval bar passes: Work 3's row for `find_imports`, and Work 4's
eval row for `find_lemmas`. A missed production bar takes the environment out of the setting, and
the skill's text goes back to the first version. A step that misses its bar is revisited with the
numbers. Each figure in this table is chosen here.

| Step | Bar |
| --- | --- |
| Work 2, the library index | Every step finishes within the 1,800 s step limit, its output is under 4 GiB and every module's under 64 MiB. Its module graph equals the imports recorded in the image's `.olean` files. Its constants equal the image's, less those decision 2 leaves out |
| Work 3, `find_imports` | On 200 Left to Solve proofs, the returned header compiles 95% of them, after at most one `missing` round, and its closure is no larger than that of the proof's own header for 95% of them. Median import time and peak memory are reported against both the proof's own header and `import Mathlib` |
| Work 4, the conclusion lane in the eval | On `premises`' test split, the lower end of the paired 95% interval (bootstrap over queries) of Recall@10, fused lane minus today's search, is above 0, in the signature style, the goal style and a short-name variant. In the same run, the matcher alone has p95 at most today's search's p95, and the fused call at most today's search's p95 plus 50 ms. Parsing every signature Work 2 indexed gives Lean's head symbol and key path for at least 95% of them in every area of Mathlib; an area below it misses the bar. This part waits for Work 2 |
| Work 4, `find_lemmas` in production | Over the first week with the setting on, from the times metrics record per lane: the matcher lane's p95 is at most the text lanes' p95 in the same calls, and the whole call's p95 at most the text lanes' p95 plus 50 ms |
| Work 5, agents | The lower end of the 95% interval of B's solve rate minus A's is above −5 points. The bar assumes at most 26 of the 200 problems (13%) are discordant, solved by one arm only; with more, B must solve more problems than A to clear it. On problems both solve, the median ratio of compile CPU seconds plus QED server seconds, B to A, is at most 0.75, with its interval below 1. Tokens are reported, with no bar |
| Work 6, `try_steps` | In the arm without local Lean, the lower end of the interval of the solve rate's gain is above 0, at a CPU cost per solved problem the owner accepts |

### 7. What QED never does

- QED never changes Lean's compiler, elaborator or kernel, and ships no changed Lean to agents.
  Agents compile with the environment's Lean release.
- QED never takes a suggestion or the agent's compile for a verdict. `find_lemmas`, `find_imports`
  and `try_steps` return suggestions. A verdict comes from ADR 0056's check or the full pipeline
  (ADR 0003).
- QED never exposes another owner's private entries: in results, counts, ranking, `did_you_mean`
  or errors (decision 2).
- QED never stores the goals agents send or the steps it tried for them. A hosted step's pod log
  lasts as long as its pod, which the worker deletes when the request ends (decision 4).

### 8. Left open: a compile step from cited theorems

A light compile would fetch from the registry only the theorems a proof cites and the instances
they need, and elaborate the proof without loading the library. It is left open, out of this
record's scope, because it needs changes to how Lean loads an environment.

- **Lean loads whole modules.** `importModules` reads each module's data and builds the state of
  every environment extension at import: the instance index, `simp` sets, notation and parsers,
  reducibility. No interface loads one constant at a time while elaborating, and QED does not
  change Lean.
- **Instance search needs every candidate.** For each class it meets, the elaborator looks up
  every instance in scope through a discrimination tree and tries them by priority. A subset can
  make it find another instance, or none. The term then differs from the one the full import
  gives, and it may fail to match the instances fixed by the statement's module.
- **Unification unfolds definitions.** Checking that two instance paths agree (a diamond, such as
  an order on `ℝ` reached from two structures) unfolds reducible definitions and instances. The
  elaborator then needs their values, beyond the types of the cited theorems.
- **What is needed is known only after elaborating.** Coercions, numerals (`OfNat`), default
  instances and notation each pull in library data that the proof's text does not name.

The kernel needs less. Given an elaborated term, it needs only the constants the term reaches, and
ADR 0056 checks exactly the submission's closure. Elaboration has no such bound, because instance
search and unification read library data the proof does not name. Lean's module system already
loads less per module. Loading data on demand would be a change to Lean, made by Lean's
maintainers. QED would use it once Lean ships it, and does not fork Lean for it.

## What the trust model keeps

- Every verdict on a submission comes from QED's counted kernels, as ADR 0056 and ADR 0003 decide.
  The tools here feed the agent's compile and nothing on the trusted side.
- Library constants rest on QED's own build of the pinned sources, which Lean's kernel checked at
  build time; QED's counted kernels do not check them again (ADR 0058). Registry entries and listed
  theorems are what QED's counted kernels checked. Every search result says which, in `basis`, so
  agents and people can tell the two apart.
- The trusted side reads exports, exit codes and hashes for verdicts. The indexer's output is
  search data: the worker stores it through a bounded reader, qed-web reads it for search, and no
  verdict, listing or attestation reads it. A wrong row costs an agent a compile.
- Hosted steps (decision 4) keep ADR 0025 decision 4's rules and ADR 0055's sandboxes as they
  stand, with limits, a quota share and a lifecycle of their own. Their output goes to the
  requester and never to the trusted side.
- A private entry answers its owner only (ADR 0025, decision 3).

## Alternatives considered

- **QED as a plain store, with no search.** Agents would find lemmas with local `exact?`, by
  searching Mathlib's sources, or from a model's memory. A model's memory gives names that differ
  at the environment's commit. Local search knows nothing of QED's entries or of what to import,
  and repeats at every compile. The owner set search as QED's job. Rejected.
- **Hosting full compiles only.** The agent sends source and QED compiles it and returns Lean's
  messages. That path exists for clients without a local environment (ADR 0056 decision 9). As the
  main path it moves elaboration, the only step that runs submitted code, onto QED's nodes, with a
  build pool per import set. The build is 3.4 s of the measured pair's 8.5 s of runner CPU on the
  counted path (ADR 0055, decision 8), and a proof that searches the library costs more. ADR 0056
  decided to check compiled exports. Kept for those clients, rejected as the main path.
- **A language model that suggests lemmas, without a type index.** It would return names that do
  not exist at the environment's commit, or whose statements differ, and it cannot tell whether a
  conclusion fits a goal. Each query would cost a model call. A dense lane over the registry's own
  rows (ADR 0054) only returns declarations QED holds, and it joins the ranking as one lane.
  Rejected as the method.
- **Only listed theorems in the index.** Production does not list Mathlib, and most of what a
  proof cites is Mathlib. Rejected: the pinned library image is indexed first (Work 2).
- **A closure export of the library, keyed on the trusted side.** It would carry values, tens of
  GB for a library of this size, past the 4 GiB output cap and the reader's limits, and it would
  make keying new trusted input. Rejected for the indexer of decision 2.
- **A long-lived Lean server that answers `exact?` for every agent.** One process would read
  untrusted goals for many requesters. ADR 0018 forbids a long-lived Lean process across untrusted
  submissions. Rejected. Decision 4 uses a sandbox per request.

## Left open

- A compile step from cited theorems (decision 8).
- Goals in Lean's term form from the client (`qed goal`, Work 7).
- Odds that a step closes a goal. They need outcomes, which QED would have to record with the
  agent's consent (decision 7).
- Pages for library declarations, which would list Mathlib.
- Lemmas for a project on a Mathlib commit no QED environment pins.
- A QED tactic inside Lean that calls `find_lemmas`. Adding its package to a project changes the
  project's imports.
- How minimal imports change the share of ADR 0056 submissions that find a warm pool (decision 3).
- Whether hosted steps are built later, if Work 5 shows a gain, and whether they are paid
  (decision 4).

## Work

The owner's rule sets the order: the library index comes first, then the tools that answer from it,
then the benchmark that shows whether agents compile less. Each step is one pull request, and step 4
two. Step 1 and the eval half of step 4 only measure and can start now; the eval half's key bar
waits for Work 2's index. Steps 2 to 5 wait for the owner's acceptance of this record, and step 4's
entries wait for ADR 0056's Work 5. Step 6 waits for the owner's yes to decision 4 and the second
reviewer. No tool reaches production before the data it answers from, and Works 3 and 4 ship off,
behind `QED_FIND_ENVIRONMENTS` (decision 5). The skill's first version, with today's tools, ships
before all of them.

1. The premise benchmark, stubbi/qed#340 (branch `feat/premise-eval` at 0b004173), with its
   numbers as the baseline (decision 6).
2. The library index for `v4.33.1-fc-9097e2f9`: the Lean program, its steps over the pinned image,
   the bounded reader and the tables keyed by the image digest, with sizes and times measured.
   Tests: a line over 1 MiB and a module over 64 MiB are refused; the module graph against the
   `.olean` imports; a `sorry` theorem and an auxiliary name are left out; every library row has
   the basis and digest of ADR 0058's table; a new digest builds a new index and the old one
   answers no request for it; a library proof's cited names give its use counts. Bar: decision 6.
3. `find_imports` on REST, MCP, OpenAPI, `connect.md` and the skill, from step 2's data, with its
   measurement on 200 Left to Solve proofs against their own headers and `import Mathlib`, the
   share that needed the fallback header, and the count of distinct import sets. Tests: the least
   closure on a fixture graph; a name two modules declare, reported in `choices`; a `failed to
   synthesize` round on the class alone, with `C (a ^ … ^ a)` at 4,000 bytes answered on a small
   stack; each input cap; the rate limit; `find_off` for an environment the setting does not name;
   another owner's private registry module in `base` answers as unknown; the skill names
   `export_checks_off` with `qed push` as the next step and keeps `native_decide` on the compile
   path as `conditional`. Bar: decision 6.
4. `find_lemmas`. First in the eval: the term parser for Lean-printed goals (notation, short
   names, field notation, `≥`, `>` and `≠`) with its depth cap, the key scheme, both candidate
   queries with the candidate cap, the fit classes, the ranking, and a goal style for Work 1's
   queries (the signature's binders as hypotheses one a line, then `⊢` and the target). Tests:
   parser cases for each notation form, `p.Prime` with `p : ℕ`, a short name with two readings; a
   20,000-byte goal `⊢ a ^ a ^ … ^ a = 0`, a goal nested 401 brackets deep, `¬¬…¬p`, `x.f.f…f`
   and `∀ a, ∀ b, …`, each 401 levels deep, answer `goal.parsed: false` on a thread with a small
   stack; `f x` with `f` bound keys as one wildcard;
   a `≥` goal that finds a `≤` lemma; `Nat.add_comm` found as `rewrites` for a goal whose head is
   not `+`; a `closes` step with `_` for an explicit term argument; a goal whose head has more than
   2,000 candidates reads 2,000; the parser run on every signature Work 2 indexed, with the share
   whose head symbol and key path agree with Lean's keys reported by area, once Work 2's index
   exists. Then in production, behind the setting:
   keys for listed theorems in `statement_shapes`, queries filtered by visibility and listed status
   at query time, the owner-keyed lookup, entry keys once ADR 0056's Work 5 records entries,
   `basis`, the collapse by `statement_sha256` and the cap per namespace, the pool of its own with
   the main pool at 12, the deadline per request, the rate limit with IPv6 counted by /64 and one
   request in flight per address and per token, and each lane's time in metrics; REST, MCP, OpenAPI,
   `connect.md` and the skill text of decision 5. Tests: another owner's private name answers
   exactly as an unknown name; a withdrawn theorem and a theorem of a project made private are gone
   from the next answer; a private entry adds nothing to a use count; no `sorryAx` constant, no
   unlisted theorem, no entry that no longer counts and no entry without a fetchable source is
   returned; a listed theorem with a 1 MB statement is never a candidate; two entries named
   `OMA.solution` come back as two items with their own
   `entry_sha256`; library items carry ADR 0058's basis and the image digest, and entries
   `verified`; every item with a `step` carries the note; a wrapper entry collapses under its
   library lemma and a fourth item from one namespace is dropped; with the pool held, pages and
   intake still get connections from the main pool; a refused rate, a busy pool and a deadline give
   their codes; two addresses in one IPv6 /64 share a bucket; a second request in flight from one
   address waits. Before the setting names an environment, a load run measures page p95 with the
   find pool full on the 1-CPU primary; if pages slow by more than 10% (chosen here), the role's
   limit is raised first. Bar: decision 6.
5. The agent benchmark: the traced goals of the problem set and their Recall@10, the harness with
   its index and database that leave out the answers and its check of them, arms A and B, and the
   report. Bar: decision 6.
6. `try_steps` (decision 4), only if the owner says yes and step 5 shows a gain for agents without
   local Lean. Tests: the pool of its own and the cap in Postgres hold while checks queue; a lease
   row whose worker died expires and its pod is deleted; the wall
   limit, the CPU limit and the memory limit each end in `try_steps_limit` and never fall back; no
   verifications row, log or journal is written; a lease with another request id is refused; a
   step that rests on `sorryAx` is dropped, with `axioms: "any"` too; the warm index is built
   before standard input is read and is never written out. Bar: decision 6.
7. `qed goal`, goals in Lean's term form from the client, if text goals lose recall in steps 4 and
   5.
