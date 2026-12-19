# 0057: Find the lemmas and imports a proof needs

Status: proposed, 19 Dec 2026. Touches search, the REST API, the MCP server, the skill and the
`qed` CLI. No decision here changes how a verdict is made or what the trusted side reads. The owner
(stubbi) reviews it. Decision 4, hosted search steps, runs Lean's elaborator on goals that agents
send, inside QED's sandboxes. That is the sandbox side of the trust boundary, so decision 4 and its
pull requests also get a second reviewer: "A change that touches the boundary gets a second
reviewer" (AGENTS.md:110). Decisions 1 to 3 and 5 to 8 do not touch the boundary. Builds on ADR
0056 (proposed, stubbi/qed#327: QED checks a compiled export against the sealed library and the
registry), ADR 0055 (the interactive lane, warm sandboxes, the library name table), ADR 0054
(proposed: the dense lane and fusion by rank), stubbi/qed#317 (the MathlibQR benchmark and the
constants lane), ADR 0048 (sealed library replay), ADR 0025 (decision 3, reuse and privacy;
decision 4, what a warm path keeps) and ADR 0018 (no long-lived Lean process across untrusted
submissions). It changes nothing that ADR 0056 decides. ADR 0053 is reserved by stubbi/qed#320.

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

**What compiling a proof does.** Lean's elaborator turns source into terms. It resolves names,
fills in implicit arguments, instances and universe levels, and runs tactics. The kernel then checks
the terms. ADR 0056 leaves the elaborator with the client and checks the export the client
compiled. Before that, much of an agent's work is finding what to cite: a theorem whose
conclusion fits the goal, under its exact name at the environment's Mathlib commit, and the module
that declares it. Tactics such as `exact?`, `apply?`, `rw?`, `aesop` and `simp` without a lemma
list run that search inside the compile. On its first use in a process, Lean's `exact?` builds,
lazily, a discrimination tree over the conclusions of the environment's theorems, looks the goal up
in it and tries the candidates. A proof that keeps such a tactic searches again at every compile,
and what it finds depends on what the file imports.

**What QED offers agents today.**

- `search_theorems` finds listed theorems by name, words and the constants a statement names. On
  MathlibQR's 388 queries whose answer QED lists, #317's constants lane raised R@10 from 0.124 to
  0.332 (0.133 to 0.337 on the test split), and from 0.221 to 0.628 for queries written as Lean
  statements. It took 133 ms at p50 and 254 ms at p95 on the eval runner
  (`docs/research/search-evaluation.md`).
- `find_statement` finds a statement by hash, and candidates by shape.
- Neither takes a goal with its hypotheses, says whether a theorem's conclusion fits a goal, answers
  within one environment, or says what to import.
- Production does not list Mathlib. The benchmark borrows a corpus of Lean v4.36.0 with Mathlib,
  450,222 declarations. The library of `v4.33.1-fc-9097e2f9` holds 10,877 modules and 612,940
  constants (ADR 0048). Its sealed replay checks them, and search does not see them.

**What imports cost.** Measured under ADR 0055 on GitHub's 4-vCPU runners, for the seven Mathlib
modules a Formal Conjectures pair imports and for all of Mathlib:

| | Seven modules | `import Mathlib` |
| --- | ---: | ---: |
| Import, warm page cache, runc | 1.08 s | 3.55 s |
| Import, warm page cache, runsc | 2.35 s | 8.84 s |
| Import, cold page cache, runc | 8.67 s | 33.7 s |
| A waiting `lean` process under runsc, host memory | 132 MB | 312 MB |
| A busy library sandbox, peak RSS | 2.5 GB | 7.9 GB |
| QED's check of one submission, cpx52 CPU (ADR 0056, decision 10) | about 8 s | about 31 s |

A Lean FRO talk in April 2026 reported that Lean's module system cut the memory of
`import Mathlib` by 48%. QED has not measured that figure. Left to Solve's compile of one proof
takes 13 to 61 s, median 18.5 s (ADR 0055); how much of it is import is not measured. At 24,000
checks an hour, ADR 0056 needs about 53 cores when submissions import a few modules and about 207,
more than the 180 allocatable on 16 nodes, when each imports all of Mathlib.

**Prior work.** Loogle finds Mathlib lemmas by the constants they name, by parts of their names and
by patterns such as `_ * (_ ^ _)` or `⊢ tsum _ = _ * tsum _`, which it matches up to instantiation.
Lean's `exact?` and `apply?` do the same for a goal, inside a compile. Both work in one Lean process
that has imported one Mathlib. Neither knows what QED verified, which environment a client compiles
in, or what a proof needs to import.

## Decision

### 1. The agent's workflow

The agent compiles. QED searches before the compile and checks after it:

1. The agent works in a QED environment, such as `v4.33.1-fc-9097e2f9`, with that environment's
   Lean release and packages, unchanged. ADR 0056 requires it: a submission whose library
   constants have other types is refused as an environment mismatch.
2. For each goal, the agent sends QED the goal as Lean prints it (hypotheses, then `⊢` and the
   target), or a statement, with words if it likes (`find_lemmas`, decision 5).
3. QED returns trusted theorems that fit, ranked. Each has its exact name, full signature,
   declaring module, environment, the record its trust rests on, and how it fits: `closes`,
   `advances`, `rewrites` or `mentions` (decision 2).
4. The agent writes steps that name those theorems: `exact`, `apply`, `refine`, `rw [...]`,
   `simp only [...]`. Decision procedures that do not search the library, such as `ring`, `omega`,
   `linarith`, `norm_num`, `positivity` and `decide`, are fine. The workflow text asks agents to
   keep `exact?`, `apply?`, `rw?`, `aesop` and `simp` without a lemma list out of what they submit:
   - a step that names its lemma elaborates without a search; a search tactic repeats its search
     at every compile;
   - under minimal imports (decision 3) a search tactic sees fewer lemmas, so a proof that relied
     on `simp`'s default set can stop compiling. `simp?` prints the `simp only [...]` to keep;
   - each named lemma is a use QED records (`declarations.uses`), which the ranking reads.

   This is advice. QED checks whatever export it receives (ADR 0056) and never refuses a proof
   for the tactics it used.
5. The agent asks `find_imports` for the import lines of everything the proof cites, and compiles
   locally with them in place of `import Mathlib`. On `unknown identifier` or
   `failed to synthesize`, it asks again with the error.
6. The agent submits the compiled export to ADR 0056's path: `qed push --check`, or
   `push_native_draft` with kind `export`. QED's counted kernels give the verdict.

An agent without a local Lean environment sends source to the compile path (ADR 0056 decision 9,
ADR 0055's interactive tier), which returns Lean's messages. Decision 4 serves that agent first.

### 2. Lemma search from goal states

**Input.** A goal as text, at most 20,000 bytes, the limit `find_statement` has: the hypotheses one
a line (`h : p.Prime`), then `⊢` and the target, as Lean prints them in an "unsolved goals" error or
the infoview. A statement or words also work. QED reads the text with `find_statement`'s parser
(`crates/qed-core/src/read/statement.rs`) and the constants lane's notation table
(`crates/qed-core/src/read/constants.rs`), without elaborating it. The hypotheses give the goal's
variables their types, so `p.Prime` with `p : ℕ` reads as `Nat.Prime p`. What QED cannot resolve
becomes a wildcard. A goal in Lean's term form, written on the client by a `qed goal` command, waits
until measurement shows that text loses recall (Work 8).

**What QED indexes.** For each declaration it can offer, per environment:

- the name, kind, declaring module and signature, as QED's printer writes them;
- the head symbol of the conclusion: the constant at the head of the type once its `∀` binders and
  hypotheses are stripped (`LE.le` for `∀ {p : ℕ}, Nat.Prime p → 2 ≤ p`);
- the conclusion's key path, close to how Lean's `DiscrTree` keys a lemma for `exact?`: the
  conclusion in preorder, one key for each constant with its number of explicit arguments, a
  wildcard for each bound variable, and literals as themselves, with instance and implicit
  arguments left out (Lean keeps implicit arguments that are types; printed text does not show
  them). `≥`, `>` and `≠` are read as Lean's reducible unfolding reads them, on both sides of a
  match: `a ≥ b` as `b ≤ a`, `a > b` as `b < a`, `a ≠ b` as `¬(a = b)`. For an `=` or an
  `↔`, also the key path of each side;
- the set of the conclusion's constants, under a GIN index;
- the number of explicit hypotheses, which `apply` leaves as new goals;
- the axioms its closure rests on;
- how many public proofs in the environment use it, from `uses`: the library's and public
  entries'. Private entries never add to the count.

The sources are the sealed library of each environment ADR 0056 serves (ADR 0048), from a closure
export of the library in a step sandbox that the trusted side reads and prints as it reads any
export (Work 4); and the listed theorems and ADR 0056 registry entries of that environment, as they
are recorded. Keys for listed theorems sit beside the constants in `statement_shapes`, computed
with them. Entries get theirs when ADR 0056's Work 5 records them, and library declarations get a
table of the same shape. All are derived, hold no verdict and can be rebuilt. The one-database
rule holds: the index lives in Postgres, and a trie in qed-web's memory is added only if Work 2's
times miss the target below.

Left out of the index:

- auxiliary declarations (`qed_core::listing::auxiliary`) and `_private` names, which a proof
  cannot name;
- every constant whose axioms include `sorryAx`. Formal Conjectures states open problems as
  theorems proved by `sorry`. Their statements would match goals well, and ADR 0056 refuses a
  submission that rests on one;
- by default, every constant whose axioms go beyond `propext`, `Classical.choice` and
  `Quot.sound`, which ADR 0056 decision 4 refuses as well. `axioms: "any"` shows them, marked.

Deprecated aliases rank last and name their replacement once the indexer of Work 6 reads Lean's
`deprecated` attribute. The export does not carry attributes.

**Matching.** Two candidate queries run in the requested environment. For `closes` and
`advances`, the candidates are the declarations whose conclusion has the target's head symbol and
whose conclusion constants all occur in the target. For `rewrites`, they are the declarations whose
conclusion is an `=` or an `↔` with a side that has the head symbol of a subterm of the target and
whose constants all occur in that subterm, for up to 64 subterms. A theorem, or one side of it, can
match a term up to instantiation only then, since instantiation replaces variables and keeps
constants. QED then matches each candidate's key path, or its side's, against the target's or the
subterm's: a wildcard of the theorem matches any subterm, a wildcard of the goal matches anything,
and a constant matches the same constant with the same number of arguments. A match is needed for
Lean to accept the step and does not make Lean accept it: the keys leave out instances, implicit
arguments and whether a variable occurs twice. Lean decides at the agent's compile.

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
reciprocal rank as ADR 0054 decision 4 has it), then the use count. A `step` is a guess that Lean
has not checked, marked `checked: "none"`. Odds that a step closes the goal would need outcomes that
QED does not record (decision 7), so the first version gives a class and a rank.

**Privacy.** ADR 0025 decision 3 and ADR 0056 decision 6 apply. A request sees the environment's
library, its public theorems and its public entries, and with a token also its owner's private
entries. The lookup reads the public rows and the requester's rows only, through indexes that lead
with the visibility scope, so another owner's private rows are never read. No result, count,
ranking, `did_you_mean` or timing depends on them, and the use count is computed from public
records only. QED does not store the goals it receives:
metrics record a request's size, time and result counts, never its text.

**Latency.** Target on production, server time, for one environment of Mathlib's size: p50 at most
50 ms and p95 at most 200 ms. The eval runner's speed varies between runs, so Work 2's gate compares
times within one run.

### 3. Minimal imports

`find_imports` takes the names a proof cites, the tactics and notation it uses and `base`, the
modules the file imports in any case (the module of the statement it proves, or a challenge's
header). It returns the smallest import set from the environment's module graph:

1. Each name resolves to the module that declares it, through ADR 0055's library name table (each
   name with every module that declares it and its `closure_sha256`, and the image's module graph),
   or to a registry entry and its registry module (ADR 0056 decision 6). A name that several
   modules declare resolves to the one with the smallest closure.
2. Each tactic and each notation token (`∑`, `∫`, `‖`) resolves to the module that declares its
   syntax. Lean's own need no import. For Mathlib's, the first version uses a fixed table of the
   tactics and notation agents use most, with a test that checks it against the library. The
   indexer of Work 6 reads Lean's parser tables in its place.
3. The set holds those modules and `base`, less every module that another member already imports,
   directly or through others. A file that names a constant must import its module or a module
   that imports it, so the closure of every valid header contains the closures of those modules.
   This set's closure is exactly their union, the least possible, and no line of it can be dropped.

The answer gives the import lines, the module count and `.olean` bytes of the set's closure beside
those of the environment's whole library, each name with its module, and the registry module
hashes that ADR 0056's `imports` field takes.

**What it cannot know** is which instances elaboration will need. Those the statement needs are in
its module's closure. An instance that links a lemma's class to the goal's type may sit elsewhere,
and the compile then fails with `failed to synthesize C T`. The agent sends that error as
`missing`. QED answers with the modules that declare a constant whose conclusion matches `C T`
through the index of decision 2. Whether a constant is registered as an instance is attribute data
the export does not carry. The indexer of Work 6 reads it, with the priorities.

**What it saves.** The Context's table: for the measured pair's seven modules, import takes under a
third of the time `import Mathlib` takes (1.08 s against 3.55 s with a warm page cache, 8.67 s
against 33.7 s with a cold one), and a busy process peaks at 2.5 GB instead of 7.9 GB. On QED's
side the kernels check exactly the closure the header names (ADR 0056 decision 2), about 8 s of
cpx52 CPU per check against 31 s. The saving shrinks when `base` already imports most of Mathlib.
Work 3 measures it on Left to Solve's proofs.

**A trade-off with ADR 0056's pools.** ADR 0056 decision 5 keeps a pool of kernel slots per import
set, and a generic pool that finalizes a submission's exact closure after the lease. Minimal
headers import less and differ more, so fewer submissions find a pool for their exact set. Work 3
counts the distinct sets on its sample for ADR 0056's choice of pools.

A wrong answer costs the agent a compile. It cannot change a verdict: the kernels check the closure
the submitted header names.

### 4. Hosted search steps (owner question, with the second reviewer)

QED runs `exact?` or `apply?` for an agent's goal in a ready build sandbox of ADR 0055 decision 2
and returns the steps that Lean's elaborator accepted there.

- **Input.** `environment`; `imports`, library modules only, since a sandbox imports compiled
  modules and registry entries are exports; and the goal as one `example` whose hypotheses are its
  binders. Intake accepts that one `example` and writes its proof itself. It refuses any other
  command, such as `macro`, `syntax`, `elab`, `initialize`, `#eval` or `set_option`, and a goal
  that holds a `by` block, `run_tac` or `by_elab`. That filter does not keep the agent's code out:
  a term can carry meta-code through such syntax, and the library may offer other ways in. So a
  request runs as submitted code, as a build's source does: one sandbox per request, used once,
  under ADR 0055 decisions 2 and 3 as they stand, with no network, outputs through the attach
  stream, the interactive lane's allowance and its 30 s CPU limit. Lean's elaborator and runtime
  are not memory safe either, which the same sandbox covers.
- **Warm state.** The sandbox imports the request's import set before its lease when a pool holds
  that set, and after the lease otherwise. The index `exact?` builds on first use could be built
  before the lease too: it derives from the library alone. That adds to the warm state ADR 0055
  decision 4 lists, so the second reviewer decides it. Until then each request builds it.
- **Output.** Each step with its tactic text, whether it closes the goal, the goals it leaves, and
  the environment, import set and Lean version it was tried in, marked `checked: "elaborator"`.
  A step is a suggestion. The verdict comes only from ADR 0056's check or the full pipeline.
  Nothing is stored or reused across requests.
- **Cost.** A pod (0.3 s in ADR 0055's model), the import (2.2 s of runner CPU for the pair's seven
  modules, 8.6 s for all of Mathlib, about 1.7 times that on cpx52), the build of `exact?`'s index
  (not measured) and the search, up to 30 s. About 4 to 45 s of cpx52 CPU per request. At 24,000
  requests an hour, 10 s each is about 67 cores, beside the 53 that ADR 0056's checks need.
- **When it is worth it.** A local `exact?` costs QED nothing, sees the agent's own definitions and
  reuses the environment the agent has imported. Hosted steps help an agent with no local
  environment, such as a chat or cloud agent without the library (1.95 GB of `.olean` for
  `v4.33.1-fc-9097e2f9`, 5.97 GB with every part, ADR 0048), and an agent whose `find_lemmas`
  answer has no `closes` item.

Recommendation: build it after the agent benchmark (decision 6) shows a gain for agents without a
local environment. The owner decides.

### 5. The skill and MCP surface

Each tool reaches the MCP server, the REST API with the same JSON, the OpenAPI document,
`connect.md` and `skill/qed/SKILL.md` in the same change (AGENTS.md, "For agents").

| Tool | REST | Title | `readOnlyHint` | Token |
| --- | --- | --- | --- | --- |
| `find_lemmas` | `POST /api/v1/lemmas/find` | Find lemmas for a goal | true | Optional; adds the owner's private entries |
| `find_imports` | `POST /api/v1/imports/find` | Find the imports a proof needs | true | Optional; adds the owner's private entries |
| `try_steps` (decision 4, if the owner says yes) | `POST /api/v1/steps/try` | Try exact? and apply? on a goal | true | Required; counts against the interactive allowance |

**`find_lemmas`.** Description: "Theorems that fit a Lean goal in one environment, from its
library, which QED's kernels replayed, and from results QED verified. Each comes with its exact
name, signature and module, how it fits the goal (closes, advances, rewrites or mentions it) and a
step to try. Use it while writing a proof, in place of tactics that search the library. Lean has
not checked the steps."

- Input: `environment` (required, such as `v4.33.1-fc-9097e2f9`); `goal` (required, at most 20,000
  bytes: hypotheses one a line and `⊢` with the target, or a statement; of several goals the first
  is read); `query` (optional words, at most 300 characters); `fit` (optional, a subset of the four
  classes); `axioms` (`standard` by default, or `any`); `limit` (1 to 50, default 20).
- Output: `answer`, one sentence; `goal`, how QED read it (`parsed`, `target`, `head`, `constants`,
  `hypotheses`, `goals_seen`); `items`, each with `name`, `kind`, `signature`, `module`,
  `environment`, `source` (`library`, `entry` or `theorem`), `trust` (for the library, the sealed
  replay it rests on and its date; otherwise `status`, `verification.id` and `finished_at`), `fit`,
  `new_goals`, `step`, `checked: "none"`, `lanes` (which lanes found it), `axioms`, `deprecated`
  (null or the replacement); `next`.

**`find_imports`.** Description: "The fewest import lines that bring the given Lean names, tactics
and base modules into scope in one environment, with each name's module. Use it before you compile,
in place of import Mathlib, and again with the error when Lean reports an unknown identifier or
fails to synthesize an instance."

- Input: `environment` (required); `names` (1 to 256 full Lean names); `tactics` (optional tactic
  names); `notation` (optional notation tokens); `base` (optional module names); `missing`
  (optional, one Lean error as printed: `unknown identifier 'x'`, `unknown constant 'x'` or
  `failed to synthesize C T`).
- Output: `answer`; `imports` (module names); `header` (the import lines as text); `closure`
  (`modules` and `olean_bytes`) and `library` (the same for the whole library); `resolved` (each
  name with its module, or its entry and registry module); `registry_modules` (hashes for ADR
  0056's `imports`); `unresolved` (each name with `did_you_mean`); `instances` (for a `missing`
  instance, the modules that declare a matching constant); `next`.

**`try_steps`.** Input: `environment`, `imports`, `goal` (one `example`), `tactics` (a subset of
`exact?` and `apply?`), `limit`. Output: `steps` (each with `tactic`, `closes`, `goals`,
`elapsed_ms`), `tried_in` (environment, imports, Lean version), `checked: "elaborator"`, `answer`
("Lean's elaborator accepted these steps for this goal in QED's sandbox. They are suggestions. A
verdict comes only from a check of your compiled proof.").

**Errors.** As today: a code, a message and `next`. An environment QED does not serve answers
`unknown_environment` with the served ones in `next`, as `POST /api/v1/modules/find` does. A goal
QED cannot read answers with `goal.parsed: false` and an `answer` that says what to fix.

**Existing tools.** `search_theorems`'s description gains "For a goal in a proof you are writing,
call find_lemmas." The MCP `instructions` gain the workflow in two sentences. `push_native_draft`
takes ADR 0056's export kind under that ADR's Work 7. No description names another search tool
(AGENTS.md, Rules).

**The skill.** The `description` in SKILL.md's front matter adds: "While proving, ask QED for
verified lemmas that fit a goal and for the imports a proof needs." A new section follows "Before
proving":

```markdown
## While proving: lemmas and imports

1. Work in a QED environment, such as `v4.33.1-fc-9097e2f9`, with its Lean release and packages.
   `find_lemmas` and `find_imports` answer for one environment.
2. For each goal, call `find_lemmas` with `environment` and `goal`: the goal as Lean prints it,
   hypotheses and then `⊢`. Add `query` with a few words when the goal says little.
3. Read `fit`. `closes`: try `exact` with the lemma. `advances`: `apply` it and prove its
   `new_goals`. `rewrites`: `rw [name]` or `rw [← name]`. `mentions`: read the signature first.
   Lean has not checked any `step`.
4. Name your lemmas: `exact`, `apply`, `refine`, `rw [...]`, `simp only [...]`. `ring`, `omega`,
   `linarith`, `norm_num` and `positivity` are fine for arithmetic. Keep `exact?`, `apply?`,
   `aesop` and `simp` without a lemma list out of what you submit. Replace `simp` with the
   `simp only [...]` that `simp?` prints.
5. Call `find_imports` with every name the proof cites, the tactics and notation it uses, and the
   statement's module as `base`. Put its `header` at the top of the file in place of
   `import Mathlib`.
6. Compile locally. If Lean reports an unknown identifier or fails to synthesize an instance, call
   `find_imports` again with the error as `missing`.
7. Submit the compiled proof with `qed push --check`. The verdict comes from QED's kernels. What
   `find_lemmas` and `find_imports` return is never a verdict.
8. Do not use `native_decide` or declare axioms. QED refuses a proof that rests on them.
```

### 6. Measuring it

**Retrieval, in `qed-search-eval`.** A new set, `premises`, built from the corpus the eval already
loads, whose records list the constants each type and value use (`type_refs`, `value_refs`):

- 1,000 theorems drawn by a hash of their names, as the statements set is, split into dev and test
  by the same hash. Each query is the theorem's goal: its hypotheses and `⊢` with its conclusion,
  as Lean prints them;
- its answers are the theorems the proof uses: `value_refs` less `type_refs`, kept when the corpus
  lists them, less a fixed stop list of the 50 theorems that proofs across the corpus use most
  (`congrArg`, `of_eq_true` and the like);
- results leave out the theorem itself and what its module declares after it, by line.
  Declarations earlier in its module stay, since its proof can cite them;
- a subset, `closing`: theorems whose proof, once its binders are stripped, applies one theorem to
  arguments. The answer is that theorem.

Metrics: Recall@10, the share of a query's answers in the first 10, averaged; R@10 as #317 reports
it, a query with some answer in the first 10; all@10, every answer in the first 10; MRR; nDCG@10;
p50 and p95 time. The baseline is today's `search_theorems` with the goal's target as `query` (cut
to 300 characters) and `find_statement` with the theorem's statement. Once ADR 0056's Work 1 has
the delta exports of 1,000 cohort pairs, a second set uses Left to Solve's: the challenge's
statement as the goal, the theorems the solution uses as answers. Goal states in the middle of a
proof need a tracer over proofs (Work 6).

**Agents.** A benchmark of whole proofs.

- **Problem set.** 200 Left to Solve pairs in `v4.33.1-fc-9097e2f9`, drawn by hash from those QED
  verified, from pull requests opened after the training cutoff of the model under test, in strata
  by proof length and import count, and 50 more as a dev slice for the tool texts. Each has a
  verified proof, so it can be solved, and the theorems that proof uses join the retrieval sets.
  The pairs' Lean files are Apache-2.0, credited to the solver each proof header names
  (`docs/sources.md`). The owner decides whether the benchmark uses them.
- **miniF2F** can be licensed: `google-deepmind/miniF2F` is Apache-2.0 (500 statements, Lean
  v4.27.0) and `yangky11/miniF2F-lean4` is MIT (488 statements, v4.24.0), as `docs/sources.md`
  records. It is not the main set. Its competition problems are solved mostly by `nlinarith`,
  `norm_num` and `omega`, so they show little about lemma search. Solutions to it circulate, some
  zipped "to avoid contamination" (`docs/sources.md`), so models have likely seen it. Its Lean
  versions are no QED environment, so it needs a port to one first. After that port, the
  DeepMind fork's test statements run as a second report, without a bar.
- **Formal Conjectures alone** is not the main set either. Most of its statements are open
  problems or `sorry` by design, so a solve rate on them shows little. Its code is Apache-2.0, and
  the Left to Solve pairs state its problems.
- **Arms.** A: the agent with Lean and the environment, without QED's tools. B: A with the skill,
  `find_lemmas` and `find_imports`. If decision 4 is built: an arm without local Lean, which sends
  source to the compile path, with and without `try_steps`.
- **Rules.** The same model and prompt in every arm, apart from the skill. Per problem: one
  attempt, at most 20 minutes, 1 million tokens and 40 compiles.
- **Measures.** Solve rate: a pass on ADR 0056's check, or on the compile path until that ships.
  Per solved problem: wall time, tokens in and out, local compile CPU seconds, compiles, QED calls
  and their server time. Medians with 95% intervals. Solve rates are compared problem by problem
  (McNemar). At 200 problems the 95% margin of a solve rate is about 7 points.

**Bars.** A step that misses its bar does not reach the skill text, and this record is revisited
with the numbers.

| Step | Bar |
| --- | --- |
| Work 2, `find_lemmas` | On `premises`' test split, Recall@10 beats the baseline by more than the 95% margin. p95 time is at most that of `search_theorems` on MathlibQR in the same run. Target, not gate: R@10 of 0.6 on `closing`, near the constants lane's 0.628 for Lean statements |
| Work 3, `find_imports` | On 200 Left to Solve proofs, the returned header compiles 95% of them, after at most one `missing` round. Median import time and peak memory are at most half those of `import Mathlib` on the same runner |
| Work 5, agents | Arm B solves as many problems as arm A within the paired margin, and cuts median compile CPU seconds or median tokens per solved problem by at least 25% |
| Work 7, `try_steps` | In the arm without local Lean, it raises the solve rate by more than the margin, at a CPU cost per solved problem the owner accepts |

### 7. What QED never does

- QED never changes Lean's compiler, elaborator or kernel, and ships no changed Lean to agents.
  Agents compile with the environment's Lean release.
- QED never takes a suggestion or the agent's compile for a verdict. `find_lemmas`, `find_imports`
  and `try_steps` return suggestions. A verdict comes from ADR 0056's check or the full pipeline
  (ADR 0003).
- QED never exposes another owner's private entries: in results, counts, ranking, `did_you_mean`,
  errors or timing (decision 2).
- QED never stores the goals agents send or the steps it tried for them.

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

The kernel needs less. Given an elaborated term, it needs only the constants the term reaches,
and ADR 0056 checks exactly the submission's closure. Elaboration has no such bound, because
instance search and unification read library data the proof does not name. Lean's module system
already loads less per module. Loading data on demand would be a change to Lean, made by Lean's
maintainers. QED would use it once Lean ships it, and does not fork Lean for it.

## What the trust model keeps

- Every verdict comes from QED's counted kernels, as ADR 0056 and ADR 0003 decide. The tools here
  feed the agent's compile and nothing on the trusted side.
- The trusted side reads exports, exit codes and hashes. The index's data reach QED by existing
  paths: the library's export from a step sandbox, read by QED's reader, and the records of runs.
  qed-web reads the index for search only. A wrong key costs an agent a compile.
- Hosted steps (decision 4) keep ADR 0025 decision 4's rules and ADR 0055's sandboxes as they
  stand. Their output goes to the requester and never to the trusted side.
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
  entries (ADR 0054) only returns declarations QED holds, and it joins the ranking as one lane.
  Rejected as the method.
- **Only listed theorems in the index.** Production does not list Mathlib, and most of what a
  proof cites is Mathlib. Rejected: the sealed library is indexed (Work 4).
- **A long-lived Lean server that answers `exact?` for every agent.** One process would read
  untrusted goals for many requesters. ADR 0018 forbids a long-lived Lean process across untrusted
  submissions. Rejected. Decision 4 uses a sandbox per request.

## Left open

- A compile step from cited theorems (decision 8).
- Goals in Lean's term form from the client (`qed goal`, Work 8).
- Goal states in the middle of proofs for the retrieval sets, from a tracer (Work 6).
- Odds that a step closes a goal. They need outcomes, which QED would have to record with the
  agent's consent (decision 7).
- Pages for library declarations, which would list Mathlib.
- Lemmas for a project on a Mathlib commit no QED environment pins.
- A QED tactic inside Lean that calls `find_lemmas`. Adding its package to a project changes the
  project's imports.
- How minimal imports change the share of ADR 0056 submissions that find a warm pool (decision 3).
- Whether hosted steps are paid, as the interactive allowance is left open in ADR 0055.

## Work

Each step is one pull request. Step 1 only measures and can start now. The others wait for the
owner's acceptance of this record. Step 7 also needs the owner's yes to decision 4 and the second
reviewer.

1. The `premises` set in `qed-search-eval` with its `closing` subset and its baseline: Recall@10,
   R@10, all@10, MRR and times for today's `search_theorems` and `find_statement` (decision 6).
   Days.
2. The conclusion lane: key paths and head symbols in `statement_shapes`, the candidate query and
   the matcher, fit classes and ranking, and `find_lemmas` on REST, MCP, OpenAPI, `connect.md` and
   the skill, for listed theorems and entries. Gated on step 1's set.
3. `find_imports` from the module graph, with its measurement on 200 Left to Solve proofs: import
   time, peak memory, compile success and distinct import sets, against `import Mathlib`.
4. The library index: a closure export of each sealed library ADR 0056 serves, in a step sandbox,
   read, printed and keyed by the trusted side, so both tools answer for Mathlib in production,
   `v4.33.1-fc-9097e2f9` first. Uses ADR 0055's name table where it has shipped.
5. The agent benchmark: the harness, the dev and test slices, arms A and B, and the report.
6. The Lean-side indexer, for the misses step 5 shows: Lean's own `DiscrTree` keys, instances with
   their classes and priorities, the `simp` and `deprecated` attributes, tactic and notation
   syntax and their modules, and goal states traced from proofs.
7. `try_steps` (decision 4), with the second reviewer, if the owner says yes and step 5 shows the
   gain.
8. `qed goal`, goals in Lean's term form from the client, if text goals lose recall in steps 1
   and 5.
