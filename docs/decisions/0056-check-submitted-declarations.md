# 0056: Check submitted declarations against the registry

Status: proposed, 19 Dec 2026, revised the same day after review round 1 and for the owner's
decision on library images (below). Touches verdict soundness and the trust boundary (decisions 1
to 8, 12 and 13): the owner (stubbi) reviews it, and so does a second reviewer: "A change that
touches the boundary gets a second reviewer" (AGENTS.md:110).

**Precondition.** AGENTS.md principle 1 makes an entry public only after "a sandboxed build, an
export of the compiled environment, a replay through every kernel QED runs, and an axiom check". On
this path QED builds nothing: the submitter sends the export. Every entry this record would make
public, and every lookup that finds one, needs principle 1 amended first. The proposed wording is
question 1 of "For the owner". This pull request does not edit AGENTS.md. Work 2 to 10 wait for the
owner's acceptance of this record and of that amendment.

**The library is taken as given.** The owner decided on 19 Dec 2026 that Formal Conjectures and
Mathlib can be trusted as given ("we can trust them. no need to re verify them"). ADR 0058 (pending,
branch `feat/library-given`) takes a library image built from pinned upstream sources as given, as
the toolchain's compiled modules already are: runs list without a sealed replay set, and no replay
holds jobs. In this record the library is therefore the pinned library image, taken as given. Its
constants rest on upstream's Lean kernel. The submission's declarations and every registry entry
are checked by QED's counted kernels (decision 5).

Builds on ADR 0055 (accepted; decisions 1 to 7 and its Work list), ADR 0058 (pending: the pinned
library image, taken as given), ADR 0052 (counted kernels per Lean version, their gate and
re-checks), ADR 0053 (proposed, stubbi/qed#320: adoption of a stopped worker's steps, and the
journal of an ended attempt), ADR 0025 (decision 3, reuse and privacy; decision 4, what a warm path
keeps), ADR 0026 (an environment per module's own closure), ADR 0023 (module records), ADR 0046
(pair groups), stubbi/qed#314 (a name a module shares with its imports), stubbi/qed#318 (the
analysis child, merged as e2d655c9) and stubbi/qed#325 (identical inputs, open). ADR 0057 (proposed,
stubbi/qed#329) builds on this record.

Amends, for runs of the kind added here only:

- ADR 0055: its Work list and the part of its decision 2 that makes warm build sandboxes (decision
  11); decision 6's verdict rule (decision 5); decision 1's fallback to "the existing path", which
  for this kind is the batch path of decision 12, and its fallback after 30 s of CPU, which here
  needs the request's opt-in (decision 4); decision 7's key, and its rule that reuse starts again
  at every release, for the kernel results of entries (decision 6).
- ADR 0025 decision 3, which reuses whole results under the resolved key. Decision 6 adds reuse of
  kernel results per declaration across verifier releases, in a sealed run of its own.
- ADR 0052 decision 8 ("New runs use it"). A submission is checked in the old environment until
  the successor's re-checks of the entries it imports are done (decision 13).

## Context

**The goal.** The owner set it on 19 Dec 2026. QED must become the backend of Left to Solve
(lefttosolve.com). It must verify everything Left to Solve verified before: a cohort of 66,260
Formal Conjectures pairs in environment `v4.33.1-fc-9097e2f9`. It must then handle Left to Solve's
traffic "and even much faster than that (say 100x)", while staying "independent and bigger than
that".

**The direction.** The owner's words, 19 Dec 2026: "we don't need compilation but only verification
and once verified can add it to our registry again and use the registry as lookup for future
verifications as well".

**What a check costs today.** Measured on 19 Dec 2026:

| What | Measured | Source |
| --- | --- | --- |
| A Formal Conjectures pair: Lean's elaboration of the proof | about 1.1 s | ADR 0055, Context |
| The same pair: each counted kernel's check of the run's new declarations | 0.02 to 0.2 s | ADR 0055, Context |
| Imports of the library per pair, across its steps | 6 to 8 | ADR 0055, Context |
| A counted kernel step of that pair, CPU on the runners, import included | 2.1 s each | ADR 0055, decision 8 |
| A delta export of that pair | about 0.1 s | ADR 0055, decision 8 |
| A course file, every step of `qed-verify run` in one container | 0.91 s native (runc), 1.78 s under runsc | ADR 0055, Context |
| Production throughput | about 25 to 30 verify jobs an hour | ADR 0055, decision 8 |
| A repeated private draft answered from #325's cache, in CI against Postgres | 3.8 ms at p50, 7.1 ms at p95 | #325's test `latency_of_a_repeated_draft`, 60 rounds, CI run 50498828762 at `e09f06a5` |

**The traffic.** The owner's scaling report of 18 Dec 2026 counts the pull requests opened on
GitHub in lefttosolve2/open-math-agents: 5,769 on 17 Dec and 5,729 on 18 Dec, the second counted
between 22:20 and 22:45 UTC that day. That is about 240 an hour. 100 times that is about 24,000 an
hour, roughly 7 a second. A pull request carries a solution and, when its challenge is new, the
challenge's modules (decision 10).

**Where the time goes.** Of a pair's work, Lean's own share is the elaboration (1.1 s) and the
kernels' check of the new declarations (0.2 s at most). The rest is importing the library again in
each step. Elaboration is also the only step that runs code from the submission: tactics, macros and
`initialize` blocks are programs. A kernel reads terms.

**What ADR 0055 planned.** Warm sandboxes compile each check: a build sandbox per import set, and an
image per hot public challenge, then slot kernels that hold the library and replay the run's
compiled modules, a delta export, and a library name table. A pair still pays its elaboration and
needs a build sandbox that runs submitted code, so a pool per import set and per challenge.

**What changes.** Left to Solve compiles every proof in its own CI already (13 to 61 s a proof, ADR
0055). If the client sends Lean's export of what it compiled, QED needs no build. It reads the
terms, resolves every name against what it already trusts, and runs its counted kernels on the new
declarations. Each declaration it checks becomes a registry entry, and later submissions use the
entry instead of checking it again. Left to Solve is the first client. The path serves any client
that compiles locally.

## Decision

### 1. Intake

A new submission kind, `export`, carries:

- `environment`: the environment id, such as `v4.33.1-fc-9097e2f9`;
- `export`: Lean's text export of the submission's new declarations, in the export format of the
  environment's Lean version (format 3.1.0 from `lean4export` v4.33.0 for v4.33.1), as
  `qed-export --delta` writes it. It holds a header with the format version and Lean's commit, the
  module's imports, the new declarations, and each constant they refer to outside themselves, by
  name with its type as the client's environment had it;
- `module`: the Lean module name the client compiled the submission as. Its registry module records
  it, and later headers import it under that name (decision 6);
- `imports`: for each import that is no module of the library image, the registry module it means,
  by hash (decision 6);
- `source`: the Lean source, for display only. No step compiles or reads it;
- for a pair, `target` (a constant of the library image, or a statement entry by hash, decision 3),
  the expected names (`OMA.solution`, then `OMA.disproof`) and `style`, as a pair spec has them
  today;
- for a challenge, `statements`: the theorems whose value is `sorry` that become statement entries
  (decision 3);
- `namespace`, where its names bind (decision 6), and visibility, private by default;
- `kernel_time`, `"check"` by default or `"batch"` (decision 4);
- `fresh`, as in #325.

A submission never carries `.olean` files or any other compiled file. A compiled module is a memory
image that Lean's reader maps without validating it (`docs/verification.md`, "What cannot be made
secure here"). QED reads one only from its own sandboxed builds. A submission that carries one is
refused.

The client runs the exporter. On the client, `qed-export --delta` imports the module's environment,
as the client's build did, and writes the declarations the module adds. The `qed` CLI archives carry
`qed-export` for each served toolchain. The exporter is untrusted, as the client is: QED reads its
output as untrusted bytes in every case, as it reads the export of a sandboxed step today.

**Off until its gate.** QED takes this kind only in the environments that the setting
`QED_EXPORT_CHECKS` names. It names none until the Qualification gate passes (Work 10). Any other
submission of this kind is refused with the code `export_checks_off` and the compile path as its
next step, and no run or entry is made.

Initial limits. The figures without a source are chosen here, and Work 1's measurement of the
cohort's delta exports sets them again:

| Limit | Value |
| --- | --- |
| Export | 16 MiB, at most 1 MiB a line, at most 20,000 new declarations, at most 256 imports (chosen here) |
| Source | 256 KiB, ADR 0055's cap for a check's source |
| Reader | the analysis child of stubbi/qed#318: its address space, 1 GiB by default (`QED_ANALYSIS_MEMORY_MIB`), and 5 s of CPU (chosen here) |
| Counted kernel, check lane | 30 s of CPU, ADR 0055's tier limit (decision 4) |
| Counted kernel, batch path | the step limit, 1,800 s (decisions 4 and 12) |
| Checks in flight | a setting per account, 4 by default as ADR 0055 allows (decision 10) |
| Requests | ADR 0055's interactive allowance per account; a token is required |

Three surfaces take it, with the same rules and errors that give a code, a message and a next step:

- REST: `POST /api/v1/native/projects/{project}/drafts` with `kind: "export"`, and the same item in
  `POST /api/v1/verification-batches`. Status, events and results are read as today.
- MCP: `push_native_draft` takes the same input, with a description that says when an agent sends an
  export and when a source.
- CLI: `qed push --check FILE.lean` builds the file in the user's Lake project, runs
  `qed-export --delta` there, looks up the registry modules of its imports by name (decision 6), and
  sends export, source, module name, environment and target. It prints the verdict.

A check goes to ADR 0055's interactive lane and streams its answer as server-sent events. A check
beyond its account's cap waits until one of the account's checks ends. A batch item, a check that
does not fit the lane or faults in it, and a retry the request asked for run on the batch path
(decision 12).

### 2. Name resolution

QED's reader (`crates/qed-verify/src/export.rs`) gains a delta mode, in which an expression may name
a constant the export does not declare. Everything else stays: bounded lines and size, sequential
indices, references only to earlier lines, no name declared twice. The reader then writes the
submission's own declarations back in a canonical form: one spelling for each value, and one order
of names, levels and expressions (first use, in declaration order), so that a kernel can write the
same bytes again from the terms it added (decision 5, rule 1). The client's types for external
constants are not in it. The kernels receive that form, never the submitted bytes, so that two
readers never read one file two ways. The attestation names both SHA-256s.

Every constant the new declarations refer to resolves to exactly one of:

1. a declaration of the environment's pinned library image, taken as given (ADR 0058, pending),
   through ADR 0055's library name table, within the import closure of the library modules the
   submission reaches. ADR 0055's rule applies as written: a name that several modules of that
   closure declare resolves only when their `closure_sha256` values are identical, and a name the
   image has only outside the closure does not resolve;
2. a declaration of the same submission;
3. an entry of a registry module the submission imports, which the submitter may see and which is of
   the submission's environment (decision 6).

A name that resolves to none of these, or to two different declarations, refuses the submission and
names the constant. The reader also compares the type the client's export gives each external
constant with what QED holds: a library constant's with the table's type hash, an entry's with the
entry's. A difference refuses the submission as an environment mismatch and names the constant. The
kernels never read those types: they use the library image's and the entries' own. A refusal at
intake is no verdict. The request ends with a reason and a next step, and no run is recorded. The
refusals of `docs/verification.md`, "Refusals", are another thing: they end a run as a fault.

A submission may only add names. A new name is refused when:

- any module of the library image declares it, inside the submission's closure or outside it (ADR
  0055's shadowing case, as in `QedU2 QedL1`);
- an entry of the submission's closure has it;
- the submission's namespace already binds it to another entry.

An imported entry is refused, and the request names it, when:

- any module of the environment's library image declares its name. A name registered before a
  library release that adds it would otherwise shadow the library's constant where both meet;
- it is of another environment, or its registry module is recorded under another Lean module name
  than the header imports;
- its stored lines no longer hash to its `entry_sha256`;
- it does not count in the environment the submission is checked in (decisions 6 and 13).

One clash is allowed, as #314 allows it (`QedModules.toReplay`, `sameTheorem`): a new theorem that
is the same, value included, as a library theorem of its name. Lean realizes equation and congruence
lemmas again in the module that needs them, so an honest export can carry one (ADR 0048, "What the
replay takes as given"). The same means the same universe parameters, type hash and value hash. The
name table holds each library theorem's value hash for this (decision 11): `closure_sha256` hashes
only a theorem's statement, so it cannot decide it. When the submission's closure holds that library
theorem, the new one is left out of the check and resolves to it. Otherwise the new one is checked
as the submission's own and becomes an entry marked as a copy; where a later closure holds both, the
name resolves under ADR 0055's rule for a name that several modules declare. Any other clash refuses
the submission. This goes further than #314, which refuses only names a module's own imports have:
an entry outlives its submission, and later submissions import it beside other modules. Two
imported registry modules that declare one name refuse the submission too, unless the two are such
copies.

**The checked environment is built from exactly that closure.** In each kernel process:

1. the library part is `finalizeImport` of exactly the import closure of the library modules the
   submission names and those its registry modules name, directly or through other registry modules,
   listed as a process of its own would list them (ADR 0026, decision 2);
2. then the entries of every registry module in its closure, in import order. Each inductive block
   goes through the kernel, and every other entry is added without a check (decision 5 says why that
   is sound). An entry marked as a copy is left out where the environment already holds its theorem,
   as `toReplay` leaves one out;
3. then the submission's own declarations, in the canonical export's order, each through the kernel.

Nothing else enters it. One submission is one unit with one header, as one module is, and its
environment holds its header's closure and nothing more. Two submissions never share an environment:
each kernel process serves one (decision 5). ADR 0026 rejected a union design, in which several
modules, each with its own header, were replayed into one environment that held all their closures,
so that one module's verdict could depend on another module's imports. Here no environment holds a
declaration that the submission's header does not reach, and no name in it binds twice.

### 3. Statement pinning

A pair names its target. The target is one of:

- a constant of the pinned library image, such as a Formal Conjectures statement;
- a statement entry the submitter may see. A statement entry is a theorem from a challenge's export
  whose value is `sorry`, such as Left to Solve's `theorem main : … := sorry`, which the challenge
  submission names in `statements`. The kernels check it like any theorem, so its type is a
  well-formed proposition. QED records it as a statement, with its type. It may be a target and is
  never a dependency: a declaration that refers to it rests on `sorryAx` (decision 4).

A library constant that rests on `sorryAx` is likewise a target only. Formal Conjectures states open
problems as theorems proved by `sorry`.

The pair check of `docs/verification.md` applies, with one change: the target's type comes from the
library image or from the entry, never from the submission. The solution's first expected name that
the submission declares must be a theorem. Its type must equal the target's type term for term once
every constant in both is resolved (decision 2): the same expression, each constant the same
declaration (the same library declaration with the same `closure_sha256`, or the same entry),
literals equal. Binder names and binder kinds are left out, as `type_sha256` leaves them out.
Universe parameters are read by position (ADR 0049). For a disproof the type is `Not` of the
target's. A difference fails the run. That is a verdict, as it is today. The counted kernels still
run, and when each exits 0 the submission's declarations become entries (decision 6): they are
checked declarations, whatever they prove.

A submission cannot redefine what the target refers to. Declaring `Nat.Prime` again is refused by
decision 2. A lookalike such as `My.Prime` is another constant, and the types differ.

**A free-standing theorem** (a submission without a target) states only its own claim. Its listing
shows:

- the statement as QED prints it from the export (`crates/qed-verify/src/pretty.rs`), with its
  `statement_sha256`. The printer shows a hidden instance argument with `@` and every argument when
  it mentions a constant the run declared. Here every constant outside the library image counts as
  the run's: the submission's own and every imported entry's. Otherwise an entry's
  `instance : OfNat Nat 2 := ⟨1⟩` would print a statement as `1 = 2`. Each library constant's binder
  kinds, which decide which arguments are hidden, come from the name table, never from the client's
  export: `type_sha256` leaves binder kinds out, so the type check of decision 2 would not catch a
  client that marks an explicit argument implicit;
- every constant the statement uses, with where it resolved, each linked: a module of the library
  image, marked as taken as given, or an entry and its namespace, marked as checked by QED's
  counted kernels. A definition of the same submission or of an entry is marked as such and
  shown with its value, since a statement about it says something about that definition only;
- its axioms, the counted kernels that accepted it, the environment, the date of the run;
- the source as decision 7 decides.

Nothing on the page says that the statement is a known problem's.

### 4. Axioms, and the kernel's time

The closure of every new declaration may rest only on `propext`, `Classical.choice` and
`Quot.sound`. The reader computes it from the export, from each library constant's axioms in the
name table, and from each imported entry's recorded axioms. It refuses a submission with:

- `sorryAx` anywhere in a closure, except the value of a statement entry (decision 3);
- `Lean.ofReduceBool` or `Lean.ofReduceNat` (`native_decide` before v4.36), and from v4.36 the axiom
  `native_decide` declares (`…._native.native_decide.ax_1_1`);
- a reference to `Lean.reduceBool` or `Lean.reduceNat` themselves, with or without those axioms;
- any declaration other than a definition, a theorem, an opaque or an inductive block with its
  constructors and recursors: a new `axiom` or a `quot` line is refused;
- any `unsafe` or `partial` declaration, the `_unsafe_rec` Lean adds for a `partial def` included.

This is stricter than the listing rule, which lists a result that rests on other axioms as
conditional (`docs/verification.md`, "Listing"). This path gives verified results only. The error
names the declaration and the axiom, and its next step is the compile path for a source that needs
more (decision 9).

**Kernel time.** A proof by `decide` makes the kernel evaluate, and a few lines can keep it busy for
minutes. Lean's kernel bounds nothing when it replays, and QED runs lean4lean with fuel that
outlasts the step limit (ADR 0050). So each counted kernel's process gets 30 s of CPU in the check
lane, enforced from outside its sandbox. A kernel that reaches it is killed, and the check ends in a
fault with the code `kernel_time_limit`, whose next step names `kernel_time: "batch"`.

A request with `kernel_time: "batch"` whose kernel reaches 30 s runs once more on the batch path
(decision 12) at batch priority, where a kernel may take the step limit, 1,800 s. The CPU of that
retry's kernels is charged to the account's monthly kernel-CPU budget for retries, a setting per
account, 0 hours by default (owner question 6). A retry while the budget is spent is refused with
the date the budget renews. A kernel that reaches the step limit ends in a fault: no verdict, never
a rejection, never a pass. A kernel that runs out of its slot's memory is a fault too, and the check
runs once on the batch path with the step memory.

So in the check lane an account's kernels hold at most two processes for each check it has in
flight, each for at most 30 s of CPU, and ADR 0055's token bucket bounds how often it starts one.
Without the opt-in and a budget the owner granted, a few lines of `decide` cost two kernels 30 s
each, once.

### 5. Kernels

The counted kernels of the environment's profile check the new declarations: the kernels built for
its toolchain (ADR 0052, decision 3). For `v4.33.1-fc-9097e2f9` that is `qed-leanchecker` and
`qed-lean4lean` (`8a3735a`). Each runs in a sandbox of its own, in a pod of its own. A profile
serves this kind only when each of its counted kernels has the export input below and passed its
gate.

**Prestarted processes, each used once.** This decision takes ADR 0055's slot kernels (decision 2)
and rejects a process that loads entries or library declarations lazily from a store:

- A slot imports the pinned library image before its lease, as trusted state (ADR 0055,
  decision 4). A pool for one import set holds `finalizeImport` of exactly that set's closure, made
  before the lease, under ADR 0055 decision 2's pool identity. A submission whose library closure
  equals the set takes a slot from that pool. A generic pool has read every module file of the
  image (`importModulesCore`, files mapped, nothing finalized) and finalizes the submission's exact
  closure after the lease, as ADR 0026's shared import does for each module. How long that takes is
  not measured (Work 1). A submission no pool serves takes a cold slot that imports after the lease:
  about 2 s under gVisor for the measured pair's seven modules, 8.8 s for all of Mathlib (ADR 0055).
- At the lease the worker writes one framed request (ADR 0055, decision 3): the canonical export and
  its SHA-256, the header's library modules, and for every registry module in the closure its hash,
  its Lean module name and the canonical lines of its entries with their hashes. The slot computes
  the closure from the header itself. It exits non-zero unless that is the closure it finalized,
  every hash matches, and every registry module the header imports is in the request under the
  name the header gives, as ADR 0055 decision 5 step 3's slot checks the headers it receives. It
  then adds the entries, parses the new declarations and adds each through its kernel, under the
  rules below. It exits 0 only when its kernel accepted every new declaration and every rule held.
- After one request the process exits and the worker deletes the pod (ADR 0055, decision 2).

Each process serves one request because the export reaches code that is not memory safe: Lean's
runtime and its C++ kernel in `qed-leanchecker`, Lean's runtime under lean4lean. An export crafted
to corrupt a process could otherwise decide the next submission's verdict. ADR 0018 forbids a
long-lived Lean process across untrusted submissions.

Lazy loading needs either a long-lived process that serves many submissions or a path from the
sandbox to a store. ADR 0055 decision 2 denies a slot all network traffic. The entries a submission
imports are few and small, so the request carries them.

**The export input.** Both counted kernels of v4.33.1 read compiled modules today. Each gains an
export input, which reads the canonical form and adds what it reads under four rules:

1. **One reading.** After it has added every constant, the kernel writes each constant it added,
   entries included, in the canonical form with a writer of its own, and exits non-zero unless the
   bytes equal the request's lines. A kernel whose parser read a construct otherwise than QED's
   reader (a projection's index, a `let` or `mdata` node, a literal, a name part with an escape)
   then fails, where it would otherwise check another term than the one QED hashed and printed.
2. **Parsers that share no code.** The two counted kernels' export parsers share no code, their
   JSON readers included. The owner decided on 19 Dec 2026, for stubbi/qed#299, that two kernels
   that share an export parser count as one family ("Require different parsers"). A parser bug the
   two shared could make both accept the same wrong term, and rule 1 would not see it, since each
   writer would reproduce what its parser misread. The environment file names each counted kernel's
   parser by source commit and path, and the listing gate (`listing::enough`) counts two kernels
   with the same parser as one family.
3. **Constructors and recursors from the kernel.** Every inductive block, new or an entry's, goes
   through the kernel, and the kernel compares every constructor and recursor it generated with the
   line the export gives, and fails on any difference. `replay` already does this for a compiled
   module (`checkPostponedConstructors` and `checkPostponedRecursors` in `Lean/Replay.lean` of
   v4.33.1 and in lean4lean's `Lean4Lean/Replay.lean`), and the export input adds through it. A
   recursor line the kernel never generated, such as a `Bad.rec` with a forged rule, would otherwise
   be checked by nothing, stored in the entry, and added without a check in every later environment
   that imports it.
4. **No name twice.** Before it adds a constant, new or an entry's, the kernel exits non-zero if its
   environment already holds that name.

The same code runs in two places: in a slot after its lease, and as a one-shot step command on the
batch path (decision 12). Before it counts it passes `deploy/lean/replay/same-verdicts.sh` in export
mode: every case of the script at the pinned verifier whose modules can be written as delta exports,
the `QedDup*` fixtures among them, each with the module path's verdict. It also passes the attack
corpus and the differential fuzzing of Qualification. The trusted side reads only each kernel's exit
code, so a run's declarations become entries only when every counted kernel exits 0.

**Entries enter without a check, except their inductive blocks.** Each imported entry was accepted
by every counted kernel of the profile the submission is checked under, with the binary the profile
names (decision 13), in its own closure. That closure is part of this environment. No name binds
twice here (decision 2, and rule 4 above), and the image declares no entry's name (decision 2).
Adding constants under new names does not change whether a declaration type-checks, so the entry's
verdict holds here. Its inductive blocks go through the kernel under rule 3.

**What rests on what.** The library part of the environment is the pinned library image, taken as
given (ADR 0058, pending). Its constants rest on upstream's build and upstream's Lean kernel, as the
toolchain's compiled modules do, and QED's counted kernels do not check them. The submission's
declarations and every registry entry are checked by QED's counted kernels, under the rules above.
A page, the API and the attestation keep the two apart (decision 3).

**Independence** (ADR 0055, decision 6). Every counted kernel runs in a sandbox of its own, never
shared with another kernel, and reads the canonical form with a parser of its own (rule 2). The
reader is trusted code outside every sandbox. No step runs submitted code. A run passes when every
counted kernel accepts and the trusted analysis of decisions 2 to 4 passes. `check:modules` has no
input here, since no compiled module comes from the submitter. `qed-modcheck` and `qed-export`'s
second line make each name of a compiled module bind to one constant (`n18_constants_swapped`,
`n19_name_twice`). In a text export each declaration line names its constant, the reader refuses a
name declared twice, the kernels read the canonical form the reader wrote, and rule 1 makes them
read it as the reader did. This amends ADR 0055 decision 6's verdict rule for runs of this kind
only.

**The answer before the seal.** As ADR 0055 decision 5 step 5 has it for a pair, the requester's
answer comes when the counted kernels and the trusted analysis are done, as `counted_result`, which
only the requester sees, while the run is unsealed. Before the answer the worker journals each
counted step in the staging bucket, as ADR 0053 decision 5 journals an ended attempt: its identity,
how its pod ended, its log's SHA-256 and length, and its outputs, here the canonical export and the
reader's output. It records the journal in the transaction that sends the answer. A worker that
stops after answering is recovered from that journal, which needs ADR 0053 to cover tier runs (ADR
0055, Work 6). Until it does, the answer waits for the seal.

**Profiles whose counted kernels read only exports.** On `v4.36-six`, nanoda, con-leche and con-ron
cannot import compiled modules. Such a profile serves this kind only once each of its counted
kernels meets rules 1 to 4, under ADR 0052 decision 3's gate. Until then a submission in such an
environment is refused at intake, with the compile path as its next step. Once it serves, trusted
code assembles the closure export from the library's closure export, which QED exports once per
import set, the canonical lines of every imported entry in import order, and the submission's
canonical delta. Every counted export kernel checks that whole closure, as today (4.2 s each for the
measured pair). A mode that loads a trusted closure without checking it is a change to each kernel,
under ADR 0052 decision 3's gate (Left open).

**Advisory kernels and the comparator** run on a closure export that trusted code assembles in the
same way, as in ADR 0055 decision 5 step 5. When they run is an owner question (decision 10).

### 6. Registry entries

When every counted kernel of a run exits 0, each of its new declarations becomes an entry. An entry
exists once its run is sealed: nothing is reused from an unsealed run (ADR 0055, decision 7).

- **Key.** `entry_sha256`, the SHA-256 of canonical JSON `qed.entry/v1`: the environment id, the
  declaration's kind, name, universe parameters, type, value (for definitions, theorems and opaques)
  and inductive block, and every constant it refers to as resolved. A library constant enters as its
  module, name and `closure_sha256`, an entry as its `entry_sha256`, a declaration of the same
  submission as its own key. A mutual block is hashed as one, as `closure_sha256` hashes one.
- **Record.** The counted kernels that accepted it (name, binary SHA-256, `qed.kernel-build/v1`
  identity, parser, verdict), the verifier, the library image's digest and the name table, the run
  and its attestation, its axioms, `closure_sha256` and `statement_sha256`, its owner, visibility
  and namespace.
- **Modules.** A run's entries form a registry module: its environment, its Lean module name (the
  `module` field of decision 1), its imports, its entries in order, and its hash
  (`qed.registry-module/v1`). Later submissions import registry modules by hash, under the name the
  module records. Human names are scoped by namespace: a namespace belongs to one account
  (`lefttosolve/…`). It binds each module name once, to one registry module, and each declaration
  name once, to one entry, for good. Every Left to Solve solution declares `OMA.solution`, so a
  client uses a namespace per unit of work, for example one per pull request. A submission may
  import any registry module it may see, whichever namespace binds it: a pull request's namespace
  imports a challenge that a public statements namespace bound. `qed push --check` resolves import
  names to hashes at intake, in the submission's namespace first and then in the namespaces the
  project's configuration lists. The attestation records hashes.
- **Lookup.** `find_statement` and `/api/v1/statements/find` find entries by `statement_sha256`, so
  a client can import a proved statement instead of proving it again.

**Privacy** follows ADR 0025 decision 3. An entry has its run's owner and visibility. A private
entry is seen and used by its owner only. A submission resolves registry modules in two scopes, its
owner's and the public one, as #325 reads two scopes. Another owner's private module is treated as
unknown, with the same response, the same path and no timing hint. A public result never rests on a
private entry: a submission whose result would be public imports public modules only, and an entry
becomes public only with or after every entry it rests on. Identical content is not shared across
owners. Another owner's identical private declaration is checked again and becomes that owner's
entry. The registry keeps an entry once per scope.

**Re-checks** follow ADR 0052. An entry counts in an environment while every counted kernel of that
environment's profile accepted it with the binary the profile names, and no active defect record
affects that binary or the verifier that judged it. When a successor S of an environment E changes
a counted kernel, the new kernel first passes ADR 0052 decision 3's gate and this record's
Qualification. The library image is not replayed (ADR 0058, pending). A `recheck` job then runs
each entry through S's kernels in its own closure in S, in dependency order, from its stored lines.
That is ADR 0052 decision 7's path 2, kernels only, and here its input is always kept: the lines
are the entry. The re-check also runs decision 2's rules again against S's image: an entry
whose name S's image declares, or whose references no longer resolve as decision 2 requires, fails
its re-check and does not count in S. An entry made in E while S exists gets its `recheck` job when
it is made. Until an entry counts in S, submissions that import it are checked in E (decision 13).
A `may_accept` defect record relists as ADR 0052 decision 6 says. The trusted checks of decisions 2
to 4 run again over an entry under each verifier release that first uses it, from stored data and
without a kernel, and are recorded per verifier digest. Only kernel verdicts carry across releases.

**Reuse.** Two kinds, keyed apart:

- **A repeated request** is answered from #325's table, under ADR 0055 decision 7's key (ADR 0025
  decision 3) with the canonical export's SHA-256 in place of the source digest. For this kind the
  normalized spec holds `kind`, the environment, the canonical export's SHA-256, `module`, the
  imported registry modules' hashes, for a pair the target (a library constant with its
  `closure_sha256`, or a statement entry's `entry_sha256`), the expected names and `style`, for a
  challenge `statements`, the namespace and the visibility. #325's prefix adds the verifier, the
  environment's descriptor, the policies and the library image's identity, and for this kind it
  adds the library name table. As in #325, only a private request takes an answer, and a request
  whose result would be public never does. A hit makes no entry and no binding, and needs none: the
  key holds the namespace, so the run that answers made them there. The same export sent with
  other expected names, another target or into another namespace misses.
- **Known declarations.** A submission whose new declarations are all entries already, each with the
  same `entry_sha256`, in its scope (its owner's entries and public ones for a private request,
  public ones only for a public request), runs no kernel. Its trusted checks of decisions 2 to 4 run
  as for any submission, against its own closure, target and namespace. Each entry must count in
  the environment it is checked in (decision 13), and the kernel results are judged under that
  environment's current profile. The answer is a run of its own, sealed, whose attestation names
  each reused entry, the run whose kernels accepted it, and those kernel results by
  `qed.kernel-build/v1` digest and binary SHA-256, as ADR 0052 decision 8's strengthen run names
  the results it reuses. It makes no new entry. It binds the submission's names in its namespace to
  the existing entries, and its registry module lists them.

Known declarations amend ADR 0025 decision 3, which reuses only a whole result under its resolved
key, and ADR 0055 decision 7, under which reuse starts again at every release. Here kernel results
carry across verifier releases, since they are bound to kernel binaries and the trusted checks run
again under the current verifier. Requests with `fresh: true` and sweeps take neither kind of reuse.

Every check that passes on the compile path (decision 9) registers its checked declarations as
entries too. Its delta export goes through the export input of decision 5 in the same run, so every
entry's lines are lines both counted kernels read under rules 1 to 4.

### 7. Source and listings (owner question 2)

The amendment of principle 1 (owner question 1) is what lets entries of this path be public at all,
under every option below. This decision says only how a listing shows the source. The verdict is
about the term. A listing can treat the source in one of three ways:

- **A. QED compiles the source before listing.** A compile run follows the check in batch room. The
  listing waits until its export gives the same entries. Each listed result then costs a compile, at
  the compile path's cost and pace (ADR 0055: about 1.25 s of elaboration and 2.4 s of import under
  gVisor for the measured pair, more in batch).
- **B. The source is shown as the author's, with a mark of its own.** The page says that QED checked
  the term the author's export holds and did not compile this text. The statement on the page is the
  one QED prints from the export, as today.
- **C. No source is shown.** The page shows the term only.

Under every option a page says that QED compiled a source only for a compile run of QED's that
built that exact source, by its SHA-256, in a sandbox, and whose delta export gives the same entries
(`entry_sha256`). Entries that match the compile of another source never give that mark.

B puts text the submitter wrote on an indexed page that says verified. That text can say anything:
comments, a docstring, a prose statement that differs from the term.

Recommendation: C on public pages. A compile of that exact source in spare room, at the lowest
priority as ADR 0052 decision 8's strengthen pass runs, upgrades the page to A's mark and shows the
source once its delta export gives the same entries. B only in the submitting account's own
signed-in view, which is not indexed. The owner decides.

### 8. Sandbox (owner question 3, with the second reviewer)

No submitter code runs while QED checks. Lean's elaborator, which runs tactics, macros and
`initialize` blocks, runs on the client. The reader parses; the kernels read terms. What each still
needs under ADR 0025:

- **The reader** is QED's Rust parser on the trusted side. It reads hostile bytes within the limits
  of decision 1, in the analysis child of stubbi/qed#318, which limits its own address space, so a
  parse that runs out of memory faults the request and leaves the worker running. It needs no other
  sandbox: it is QED's own memory-safe code and runs nothing from the export.
- **The kernels** parse hostile text with code that is not memory safe, then compute as long as a
  term asks (decision 4). An export that finds a memory bug runs code in the kernel's process. So
  each kernel keeps ADR 0025 decision 4's rules: a sandbox per check, used once; the exit code from
  the API server; no network, no credential, no service account token; a read-only root and image
  volumes; the `qed-verify` quota.

Whether the kernels' sandbox can be lighter than runsc:

- **(a) runsc, as today.**
- **(b) runc** with a seccomp allowlist of the system calls a kernel process makes, user 65534, no
  capabilities, a read-only root and no network. Code that took over the process would face the host
  kernel's system calls on that list instead of gVisor.
- **(c) Nested process sandboxes** (bubblewrap and seccomp per check) in one long-lived runsc pod
  per node, as ADR 0046 runs a pair group's members. It makes no pod per check. ADR 0046 accepted it
  only for one account's private items.

What runsc costs here: a counted kernel's import took 1.93 s under runsc against 0.77 s under runc
for the measured pair's modules, and `import Mathlib` 8.84 s against 3.55 s (ADR 0055, wall times on
the runners). The check of the new declarations is 0.02 to 0.2 s either way. A slot imports before
its lease, so runsc costs refill CPU, which is capacity, and adds little to the answer's time.

Recommendation: (a) for the first release. (c) is rejected for checks of several accounts, since
ADR 0046 accepted nested sandboxes only for one account's private items. Work 1 measures the refill
CPU on a Lean node. If it binds (decision 10), (b) gets an ADR of its own with the second reviewer.
The owner decides.

### 9. Where compiling stays

- **The /learn course.** People type source in the browser. ADR 0055's warm build sandboxes and its
  steps for a course file stay.
- **Source-only backfills, once.** Left to Solve's 66,260 pairs exist as source. QED compiles each
  once in batch, in ADR 0046's pair groups (one account's private items), exports the delta in the
  sandbox, and checks it on the batch path (decision 12). The cohort has 61,844 distinct challenge
  module keys (ADR 0046). Each becomes a registry module once, with its statement entries, and the
  solutions' checked declarations become entries. These are compile runs, so their pages may say
  that QED compiled the source (decision 7). After the backfill, Left to Solve sends exports.
- **Clients that send only source.** They keep the compile path, at its cost.
- **Sources this path refuses** for axioms or unsafe declarations (decision 4) take the compile path
  and today's listing rules.

### 10. Capacity

CPU per check, for the measured pair's counted path, in ADR 0055 decision 8's model: the runners'
CPU times 1.7 for a cpx52 thread, plus 0.3 s per pod.

| Item | Runners | cpx52 model |
| --- | ---: | ---: |
| Two counted kernels, each a refill import and the check | 2 × 2.1 s | 7.1 s, plus 0.6 s for two pods |
| Reader and analysis of the delta (not measured; ADR 0055 measured 0.56 s for the 34 MB closure) | about 0.1 s | 0.2 s |
| **Total** | **about 4.3 s** | **about 8 s** |

ADR 0055's compile path costs 16 s on its counted path for the same pair. Production today finishes
about 25 to 30 verify jobs an hour (ADR 0055, decision 8).

**Checks per pull request.** A Left to Solve pull request carries a solution and, when its challenge
is new, the challenge's modules. Each module is a submission of its own (decision 2). In the cohort,
66,260 pairs have 61,844 distinct challenge module keys, 0.93 a pair (ADR 0046). If live pull
requests are like the cohort, each brings up to 1.93 checks. How many challenge modules a live pull
request brings is not measured (Work 1).

- **24,000 checks an hour** at 8 s need 192,000 core-seconds an hour, about 53 cores busy. A cpx52
  has about 11.25 allocatable vCPU (ADR 0055: about 180 on 16 nodes), so that is about 5 nodes at
  full use and 8 at 60%, within the authorised 16. With challenges at the cohort's rate, 24,000 pull
  requests an hour make up to 46,300 checks, about 103 cores: about 9 nodes at full use and 15 at
  60%.
- **A challenge that imports all of Mathlib** costs 8.6 s of CPU per import on the runners (ADR
  0055), about 31 s per check on cpx52. 24,000 an hour then need about 207 cores, more than the 180
  allocatable on 16 nodes. Refill imports bind. What lifts them: a lighter sandbox (decision 8; the
  import's wall time is about 2.5 times shorter under runc), a fork per check from a process that
  imported once (ADR 0055's zygote, Alternatives), or restore (0.67 s against 2.35 s for the pair's
  imports, ADR 0055 decision 4).
- **Slot pods.** Two per check, 13.3 a second at 24,000 checks an hour. A slot lives for its pod's
  start (4 to 7 s, ADR 0024), its import (2 to 9 s), its check and its deletion, about 7 to 17 s, so
  about 100 to 230 slot pods exist at once, plus the ready margin. With challenges at the cohort's
  rate that is up to 25.7 a second and about 180 to 440 at once. The `qed-verify` quota's 50 pods,
  about 18 of them for sandboxes, must grow (ADR 0055, decision 8). The rate at which nodes make and
  delete pods is not measured.
- **Metric series.** 13.3 pods a second at 8 series a pod make about 9.2 million new series a day,
  and up to 17.8 million with challenges. ADR 0055 decision 8 found 5.5 million a day fills the
  store's volume in about 8 days. Per-pod series of slot pods must be dropped, as ADR 0055 decision
  8 says.
- **Memory per warm kernel environment is not measured yet.** ADR 0055 measured a waiting `lean`
  process under runsc at 132 MB of host memory with the pair's seven modules imported and 312 MB
  with all of Mathlib, the `.olean` pages shared through the node's page cache, and a busy library
  sandbox at a peak of 2.5 GB RSS (7.9 GB with all of Mathlib), most of it shared pages. A slot
  kernel holds the kernel's own state besides. At 0.3 GB each, 230 slots need about 70 GB plus the
  page cache once per node; at 2.5 GB each they need about 575 GB, more than the 357 GiB a pod can
  request on 16 cpx52. The measurement (Work 1): `qed-leanchecker` and `qed-lean4lean` in slot mode
  under runsc on one cpx52 outside production scheduling, waiting and right after a check, with 1, 8
  and 32 slots on the node, reading the pod cgroup's `memory.current` and each process's PSS, for
  the pair's seven modules and for all of Mathlib.

**Checks in flight per account** (owner question 7). ADR 0055 allows 4 checks in flight per account
(decision 1). By Little's law the checks in flight equal the arrival rate times the time per check.
Left to Solve at 100x sends about 6.7 checks a second, and up to 12.9 with challenges. At the
0.64 s target below that is 4.3 and 8.2 in flight on average, before any spread in time, against a
cap of 4. So for this kind the cap is a setting per account, 4 by default, and the owner sets a
client's cap.

**Advisory kernels (owner question 4).** The five v4.36 export kernels cost about 21 s of CPU per
pair on the runners (ADR 0055: 4.2 s each), about 37 s on cpx52. That is about 2.5 cores at today's
240 checks an hour and about 250 cores at 24,000, more than the pool. The comparator is not
measured. The requester's answer comes from the counted kernels in every option (decision 5, "The
answer before the seal"). Every option needs the principle 1 amendment of owner question 1. The
options:

- (a) every check gets the advisory kernels before its seal and listing, as ADR 0055 has it. Near
  24,000 an hour seals and listings fall behind;
- (b) the seal and the listing rest on the counted kernels, and the advisory kernels run afterwards
  in spare room, each result a run of its own that names the first, as ADR 0052 decision 8's
  strengthen pass does. Principle 1's "a replay through every kernel QED runs" would then need a
  further amendment to mean the counted kernels;
- (c) the advisory kernels on a sample;
- (d) the advisory kernels load the library image's closure without checking it, and check only the
  imported entries and the submission's declarations, as Left open proposes for counted export
  kernels. Their CPU per check would then be mostly their own load of the closure; how much is not
  measured. It changes each advisory kernel, each under ADR 0052 decision 3's gate.

Recommendation: (a) now, since today's traffic needs about 2.5 cores for them. ADR 0046 recorded
that the owner did not approve counted kernels alone for the cohort, and (a) changes nothing there.
When the oldest run with a counted result and no seal is more than an hour old, (d), kernel by
kernel through the gate. (b) only with the further amendment of principle 1 and that same measured
trigger.

**Targets.** For a check in the lane with a ready slot, provisional until Work 1:

| Phase | Basis | p50 |
| --- | --- | ---: |
| API, limits, staging | estimate | 10 ms |
| Reader, resolution, axioms, pinning | not measured | 50 ms |
| Lease, request written to both slots | ADR 0055 | 30 ms |
| Both kernels, export parse and check, at once | 0.02 to 0.2 s measured beyond import | 0.3 s |
| Exits seen by the worker | with `EventedPLEG`, ADR 0055 | 150 ms |
| Journal of the counted path in the staging bucket, before the answer | not measured, ADR 0055's estimate | 80 ms |
| Record and answer | ADR 0055 | 20 ms |
| **Total** | | **about 0.64 s** |

A ready slot for a check's exact import set exists only where a pool serves that set. How many
distinct import sets the cohort's 66,260 pairs and their challenge modules have is not known: ADR
0046 counted 56,365 distinct challenge sets, which is another count. Work 1 counts the import sets.
A check whose set has no pool takes a generic slot, whose finalize time is not measured, or a cold
slot that imports after the lease (about 2 s under gVisor for the measured pair's modules). Until
ADR 0053 covers tier runs the answer waits for the seal (decision 5), and with option (a) of the
advisory kernels the seal waits for them. A repeated private request answered from #325's table took
3.8 ms at p50 in CI against Postgres (Context). Elaboration moves to the client, where Left to
Solve's CI runs it now.

### 11. What changes in ADR 0055's Work list

| ADR 0055 Work | After this decision |
| --- | --- |
| 1. The interactive lane | Stays. Declaration submissions use it. Its fallback for this kind is the batch path (decision 12). |
| 2. Reuse of sealed results (#325) | Stays. It answers repeated declaration submissions under the key of decision 6; entries add reuse per declaration (decision 6). |
| 3. Measure on one Lean node | Stays, with Work 1 here. |
| 4. `qed-verify slot`, the allocator, the attach channel | Stays. Kernel slots use them. |
| 5. Slot modes of the counted kernels, the delta export, the name table | Stays. The counted kernels gain an export input, in slot mode and as a step command (decision 5). The delta export also ships to clients in the CLI. The name table gains each constant's type hash and binder kinds, and each theorem's value hash. |
| 6. Images and pools per hot public challenge; the counted result | The counted result and its journal stay. Images and build pools per challenge are needed only for /learn and source-only clients. Statement entries take a challenge's place on this path. |

Warm build sandboxes (ADR 0055 decision 2, and decision 5 steps 1 and 2 for a pair) are needed only
for /learn and for clients that send only source.

### 12. The batch path

ADR 0055 sends a check that leaves the lane to "the existing path", a run of step Jobs (ADR 0024).
This kind has no such path today, so this decision makes one. It takes batch items of this kind,
checks that do not fit the lane or fault in it, retries of kernel time that a request asked for
(decision 4), and the backfill (decision 9).

A batch run is a run of step Jobs at batch priority, on the existing executor:

1. The reader runs in the worker's analysis child (#318), as for the lane. A refusal ends the
   request at intake, before any Job.
2. Each counted kernel is a step Job of its own under gVisor, with the step limit (1,800 s) and the
   step memory. Its command is the kernel's export input as a one-shot command: it imports exactly
   the closure the header names from the mounted library image, reads the same request a slot reads
   (decision 5) from a file a `collect` Job copies onto the run's volume, and adds under rules 1
   to 4. The code is the slot mode's; only where the import happens and where the request comes
   from differ.
3. The advisory steps run on the assembled closure export, as the export kernels run today.
4. `analyze` and `seal` run in the worker.

No build step and no export step runs. The attestation names the path. A batch run's verdict rule is
the lane's (decision 5, Independence), and Qualification requires the same verdicts from both.

### 13. A kernel change keeps the old environment serving

When a successor S of an environment E changes a counted kernel (ADR 0052, decisions 7 and 8), the
new kernel passes ADR 0052 decision 3's gate and this record's Qualification before S serves.
Round 1 found that a submission would then wait 16 to 38 hours for S's library replay (ADR 0048,
decisions 7 and 9). Under ADR 0058 (pending) the library image is taken as given, so no replay
holds jobs and that wait is gone. What remains is the entries: they reach S only through `recheck`
jobs, which run in spare room within a monthly budget and never take a turn from a user's request
(ADR 0052, decision 7). A submission held for the re-checks of the entries it imports would wait
for spare room. So:

- A submission is checked in S when every entry it imports counts in S (decision 6). Otherwise it is
  checked in E, with E's kernels and pools, and it is not held.
- An entry made in E is an entry of E. It reaches S by its re-check, as every entry of E does.
- E stops serving this kind when every entry of E counts in S or failed its re-check there.
- E stops at once when an active `may_accept` defect record affects a counted kernel of E, its
  verifier's trusted side or its image (ADR 0052, decision 6). A submission that S
  cannot take yet then waits for the re-checks of the entries it imports, and the API names them.
- While E serves, its pools stay, beside S's (owner question 5).

This amends, for this kind only, ADR 0052 decision 8 ("New runs use it"). Every other kind keeps it.

## What the trust model keeps

- Every verdict comes from QED's counted kernels, each in a sandbox of its own, used once. The
  client's compiler, exporter and kernels decide nothing.
- The trusted side reads exports, exit codes and hashes it computed (ADR 0003, decision 1). The
  export now comes from the submitter. Its bytes were untrusted before too.
- Each counted kernel reads the canonical form QED's reader wrote, with a parser that shares no code
  with the other counted kernel's, and must write it back byte for byte. Constructors and recursors
  are always the ones the kernel generated.
- Library declarations are taken as given (ADR 0058, pending): they rest on the pinned upstream
  sources' build and upstream's Lean kernel, as the toolchain's compiled modules do. QED's counted
  kernels do not check them. An entry rests on the counted kernel binaries that accepted it, and on
  re-checks when they change (ADR 0052).
- A private input answers its owner only, and no public result rests on it (ADR 0025, decision 3).
- A page says that QED compiled a source only when QED built that exact source (decision 7).

## For the owner

Each question has a recommended answer.

1. **Amend AGENTS.md principle 1.** This is the precondition of the whole record. Today it reads:
   "An entry is public only after a QED verification passed: a sandboxed build, an export of the
   compiled environment, a replay through every kernel QED runs, and an axiom check." Proposed:

   > 1. **Only what we verified.** An entry is public only after a QED verification passed: an
   >    export of its declarations, made by a sandboxed build of the source or sent by the
   >    submitter and resolved against the pinned library image and the registry; a replay
   >    through every kernel QED runs; and an axiom check. A page says which of the two the export
   >    was, and says that QED compiled a source only when QED built that exact source. Anything
   >    else (queued, failed, imported claims) is labelled as such and is never indexed by search
   >    engines.

   Recommended: accept this wording. The alternative is to leave principle 1 as it is, and then this
   path answers private checks only: nothing it checks is listed, indexed or found by search. ADR
   0058 (pending) changes what principle 1 means for the library image; the two amendments become
   one wording when both are accepted.
2. **Decision 7, how a listing shows the source.** A: QED compiles the source before listing. B: the
   source as the author's, with a mark of its own. C: no source. Recommended: C on public pages,
   upgraded to A's mark with the source shown once a compile in spare room of that exact source (by
   SHA-256) gives the same entries; B only in the submitting account's own signed-in view.
3. **Decision 8, the kernels' sandbox.** (a) runsc as today; (b) runc with a seccomp allowlist; (c)
   nested process sandboxes in one runsc pod per node. Recommended: (a). Reject (c) for checks of
   several accounts (ADR 0046). Consider (b) only after Work 1 measures refill CPU on a Lean node,
   in an ADR of its own with the second reviewer.
4. **Decision 10, when the advisory kernels run.** (a) before every seal and listing; (b) after the
   seal, in spare room; (c) on a sample; (d) loading the library image's closure without checking
   it and checking only entries and the submission. Recommended: (a) now, about 2.5 cores at today's
   traffic; (d) when the oldest run with a counted result and no seal is more than an hour old,
   each kernel through ADR 0052 decision 3's gate. (b) needs principle 1 amended further and the
   same measured trigger.
5. **Decision 13, a kernel change.** Keep checking in the old environment until the successor's
   re-checks of a submission's imported entries are done, or hold the submission for them. Under
   ADR 0058 (pending) there is no library replay to wait for. Recommended: keep the old
   environment, except under a `may_accept` defect record. Its pools stay beside the successor's
   while both serve.
6. **Decisions 4 and 12, the batch path and kernel time.** This kind's batch items and fallbacks run
   as step Jobs (decision 12). A check past 30 s of kernel CPU either retries there every time, as
   ADR 0055's fallback does, or only when the request asked for it, charged to a monthly kernel-CPU
   budget per account. Recommended: the opt-in, with a budget of 0 hours by default that the owner
   raises per account.
7. **Decision 10, checks in flight per account.** Either 4 for every account, as ADR 0055 has it, or
   a setting per account. Recommended: a setting per account for this kind, 4 by default. For a
   client the owner names, the cap is the arrival rate Work 1 measures times the p95 time of a
   check, doubled. At the 0.64 s target, Left to Solve at 100x needs more than 4 on average (4.3),
   and more than 8 with challenges (8.2).

## Qualification

ADR 0018's qualification applies, as in ADR 0055. The gate: on 1,000 pairs drawn from the cohort and
on the corpus's good pairs, this path passes exactly what the compile path passes, in the lane and
on the batch path, and every fail of the compile path is a fail or a refusal here. The attack corpus
gains these cases, each through this path, each named with the result it expects:

- **Shadowing a library name:** an export that declares `Nat.add`; one that declares a name a
  library module outside its closure declares (the shape of `QedU2 QedL1`); one that declares a name
  an imported entry has; two imported registry modules that declare one name; a theorem the same as
  the library's of its name, value included, inside the closure (left out, the shape of `QedDupI`)
  and outside it (checked, an entry marked as a copy); and one with another proof (`QedDupT`),
  refused through the name table's value hash.
- **A name registered ahead of a library release:** an entry `Foo.bar` made in E, then a successor
  S whose image declares `Foo.bar`. Its re-check into S fails decision 2's rules; a submission in S
  that imports it is refused; a slot request that names it makes both counted kernels exit non-zero
  (decision 5, rule 4).
- **A forged inductive block:** a `Bad.rec` line whose rule differs from the recursor the kernel
  generates, and a constructor line that differs from the generated one. Each new, which both
  counted kernels fail, and each as an imported entry whose stored lines carry it and still hash to
  its `entry_sha256`, which both counted kernels fail in the importing submission.
- **A parser that reads otherwise:** for a projection's index, `let` and `mdata` nodes, natural
  number and string literals, name parts with escapes and universe levels with `imax`, a canonical
  line a kernel's parser reads as another term, which that kernel's writer then fails to reproduce
  (rule 1). Differential fuzzing: terms built in Lean, written with the environment's exporter and
  read by QED's reader, are read from QED's canonical form by each counted kernel's parser, which
  must give back the same `Expr`, binder data included (`Expr.equal`); and for every mutated export
  that QED's reader accepts, each kernel's writer reproduces the canonical form byte for byte.
- **Slot-shaped forgeries in export mode:** a header that names a closure other than the slot's; a
  request whose entry lines do not hash to the hashes it names; an `imports` map that points an
  import to a registry module recorded under another Lean module name, or of another environment;
  a request that leaves out a registry module the header imports; a canonical export whose SHA-256
  differs from the one the request names.
- **A redefined definition used in the statement:** a pair whose solution states its theorem about
  its own `Prime` (a fail: the types differ); an export that declares the target's definition again
  (refused); a free-standing theorem about its own definition, which passes and whose page marks the
  definition as the submission's.
- **A misleading printed statement:** a free-standing theorem that uses an imported entry's
  `instance : OfNat Nat 2 := ⟨1⟩`, printed with `@` and every argument; a client export that marks a
  library constant's explicit argument implicit, printed with the name table's binder kinds.
- **A smuggled axiom:** a new `axiom`; an axiom named `propext` in another namespace
  (`n05_axiom_named_propext`); a `quot` line; a library theorem that rests on `sorryAx`, used as a
  lemma; a statement entry used as a lemma; an entry whose stored export no longer hashes to its
  `entry_sha256`, which is refused.
- **`native_decide`:** `Lean.ofReduceBool`, `Lean.ofReduceNat`, and from v4.36 the axiom it
  declares; a reference to `Lean.reduceBool` or `Lean.reduceNat` without either axiom.
- **A statement mismatch:** a weaker statement; universe parameters used the other way round
  (`n22_universe_swapped`) and at one universe (`n23_universe_diagonal`); a disproof of a target
  stated as a proof; a solution written with `type_of%` and renamed universes, which passes (ADR
  0049).
- **Reuse:** an export that passed naming `X`, sent again naming `Y`, which #325 does not answer;
  the same export in a new namespace, which #325 does not answer and a known-declarations run
  answers, binding the names there and naming the reused kernel results in its attestation; a
  public request whose declarations are known only as private entries, which runs its kernels;
  `fresh: true`, which runs.
- **A kernel change:** a successor whose new kernel has passed its gate, with no hold for a library
  replay; a submission whose imported entry has no result in S yet, checked in E and not held; one
  whose imported entries all count in S, checked in S; a `may_accept` record against a counted
  kernel of E, under which a submission S cannot take waits.
- **Limits per account:** a fifth check in flight at a cap of 4, which waits; a `decide` proof past
  30 s without the opt-in, a fault with `kernel_time_limit`; with the opt-in and the budget spent,
  refused with the date it renews; with the opt-in and budget left, a retry on the batch path that
  faults at the step limit.
- **The path off:** with `QED_EXPORT_CHECKS` not naming the environment, a submission of this kind
  is refused with `export_checks_off`, and no run or entry is made.
- **A malformed or huge export:** a forward reference; a name declared twice (`n19_name_twice` in
  text); a line over 1 MiB; a file over 16 MiB; 20,001 declarations; an expression nested past the
  reader's bounds; a term whose unshared size is exponential; an unknown format or Lean commit in
  the header; an export whose canonical form differs from its bytes, read by the kernels in the
  canonical form; a submission that carries an `.olean`.
- **A reference to someone else's private entry:** by module hash and by name in their namespace,
  each with the same response, statements and timing as a hash that does not exist.
- **Others:** an `unsafe` definition and a `partial def`; a library constant or an entry typed
  differently on the client (refused as an environment mismatch, naming it); an inductive type whose
  recursor proves `False` under lean4lean `61ff34d` (lean4lean `ba5cc53`'s case), rejected by both
  counted kernels; an imported entry whose kernel binary the profile no longer names, which sends
  the submission to E (decision 13).

Every attack of `crates/qed-verify/tests/attacks.rs` whose solution can be written as an export also
runs through this path and must end non-pass.

## Alternatives considered

- **Load library declarations lazily from a database while compiling.** Tactics search the whole
  environment: `simp` sets, instances, discrimination trees and other extension state must be in
  memory, and tactics are code. Compiling with a lazily loaded library would still run submitted
  code per submission in a sandbox, and would need the whole environment for it. Rejected.
- **Accept `.olean` files.** They are memory images that Lean's reader maps without validating them.
  Today QED reads one only from its own sandboxed build, and `qed-modcheck` still checks it
  (`n12_split_module_parts`, `n18_constants_swapped`, `n19_name_twice`). Rejected.
- **Trust the submitter's kernel.** A source's own claim that something compiles is never enough to
  list it (AGENTS.md, "What QED is"). Every verdict comes from a run QED operates (ADR 0003,
  decision 1). Rejected.
- **One kernel.** The listing rule needs the toolchain's own checker and a kernel of another family,
  and each toolchain counts the kernels built for it (ADR 0052, decision 3). Rejected.
- **One export parser for both counted kernels.** Less code to write. Under the owner's rule for
  stubbi/qed#299 the two would count as one family, and the listing rule would not be met. Rejected.
- **Check every imported entry again in each submission.** No entry would enter without a check. It
  costs kernel time for every import, every time, and repeats the work the registry exists to save.
  Inductive blocks, where a stored line could differ from what a kernel generates, go through the
  kernel anyway (decision 5, rule 3). Rejected.
- **Hold submissions while a successor's re-checks of their entries run.** Re-checks wait for spare
  room within a monthly budget (ADR 0052, decision 7). Rejected for decision 13.
- **Compile every check in warm sandboxes** (ADR 0055 as the main path). It runs submitted code in
  every check, needs a build pool per import set and an image per challenge, and costs about twice
  the CPU on the counted path (decision 10). It stays for /learn and source-only clients.
- **A long-lived kernel process for many submissions.** It would remove refill imports. A crafted
  export that corrupts it would decide later verdicts, and ADR 0018 forbids it. Rejected.

## Left open

- Counted kernels that read only exports (nanoda, con-leche, con-ron on `v4.36-six`) loading a
  trusted closure without checking it, each through ADR 0052 decision 3's gate.
- Lifting refill CPU: a lighter sandbox (decision 8), a fork per check (ADR 0055's zygote), restore
  under runsc (ADR 0055, decision 4).
- When the advisory kernels run, once traffic nears the pool's limit (decision 10).
- ADR 0046's pair groups on the batch path: several members' kernel steps in one batch pod, for one
  account's private items.
- Storage of entries and of their exports, from Work 1's sizes.
- Whether a namespace can be handed to another account. A binding is never changed.
- Entries are per environment. A successor environment carries them by re-check (decisions 6 and
  13). Another toolchain has its own.
- Whether each public entry gets a page of its own, indexable once verified.
- Whether the interactive allowance is paid (as ADR 0055 left it).
- Registry search in place of the lemma search that `exact?`, `apply?`, `rw?` and `simp` without a
  lemma list run inside a compile. The owner asked on 19 Dec 2026 whether agents could use QED's
  registry search for that. ADR 0057 (proposed) decides how: the agent asks QED for the verified
  lemmas that fit its goal and for the imports they need, names those lemmas in its proof, compiles
  with the environment's Lean release, and sends the export to this path, which checks it as it
  checks any other. Search quality therefore matters: on MathlibQR's 388 queries whose answer QED
  lists, the right statement in the top 10 rose from 12.4% to 33.2% with #317's ranking by
  statement constants (`docs/research/search-evaluation.md`). A light compile step that fetches only
  the cited theorems and their instances from the registry stays open in ADR 0057 (decision 8). Lean
  loads an environment by whole modules, and instance search needs every instance in scope, so that
  step would need changes to how Lean loads an environment.

## Work

Each step is one pull request. Steps 2 to 10 wait for the owner's acceptance of this record and of
the principle 1 amendment ("For the owner", 1). Steps 2 to 6, 8 and 10 touch the trust boundary and
need the second reviewer. Every step ships behind `QED_EXPORT_CHECKS`, which names no environment
until step 10 (decision 1).

1. Measure, with ADR 0055 Work 3: delta exports of 1,000 cohort pairs (bytes, lines, new
   declarations, external constants); the reader's time and peak memory on them; the distinct import
   sets of the 66,260 pairs and of their challenge modules, which decide the pools of decision 5;
   how many challenge modules a live Left to Solve pull request brings (decision 10); the p95 time
   of a check, for the caps per account; slot kernel memory as decision 10 says; `finalizeImport`
   after the lease in a generic slot; refill CPU under runsc and runc. It sets the limits of
   decision 1 and the figures of decision 10.
2. `qed-export --delta` for v4.33.1 with the import header, the external constants and their types,
   and the second-line check; the library name table with each constant's type hash and binder kinds
   and each theorem's value hash (ADR 0055, Work 5).
3. The reader's delta mode: external references, the canonical form, the limits, name resolution,
   axioms and statement pinning, in the analysis child of #318; the printer's rules for constants
   outside the library image and for binder kinds (decision 3); the attack corpus of Qualification.
4. The export input of `qed-leanchecker` and `qed-lean4lean` under rules 1 to 4 of decision 5, in
   slot mode and as a one-shot step command, with parsers that share no code; each kernel's parser
   in the environment file and in `listing::enough`; `same-verdicts.sh` in export mode; the
   differential fuzzing.
5. Registry entries and modules: the migration, `qed.entry/v1`, `qed.registry-module/v1` with its
   environment and Lean module name, namespaces, the two scopes, statement entries, and the record
   of trusted checks per verifier.
6. The run kind on ADR 0055's lane and slots (its Work 1 and 4) and on the batch path (decision 12):
   attestation fields; the counted result with its journal, which waits for ADR 0053 to cover tier
   runs and for ADR 0055 Work 6's journal, the answer waiting for the seal until then; #325's key
   for this kind; known-declarations runs; the cap per account and the kernel budget for retries.
7. Intake surfaces: REST and batch items, MCP, `qed push --check` with `qed-export` in the CLI
   archives; the OpenAPI document, `connect.md`, `skill/qed/SKILL.md`, and the trust boundary in
   `docs/verification.md`.
8. Re-checks of entries when kernels change, with ADR 0052 Work 4 to 8, decision 2's rules run again
   on re-check, and decision 13's routing between E and S.
9. Listings as the owner answers decision 7.
10. The Qualification gate on 1,000 cohort pairs. Then `QED_EXPORT_CHECKS` names
    `v4.33.1-fc-9097e2f9`, and the backfill of the 66,260 pairs runs (decision 9).
