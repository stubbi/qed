# 0056: Check submitted declarations against the registry

Status: accepted, 19 Dec 2026, by the owner (stubbi), with the owner's answers to questions 1 to 7
of "For the owner". Revised the same day after review rounds 1 to 3 and for the owner's decision on
library images.
Touches verdict soundness and the trust boundary (decisions 1 to 8, 12 and 13), so a second
reviewer reviewed it in every round, as AGENTS.md ("Architecture") requires.

Amended 19 Dec 2026, owner accepted: two reader rules, found when the reader met real modules of
`Init` and judged sound by the second reviewer of stubbi/qed#355. In decision 2, a new private
constant whose display name is a library constant's is accepted when it is the same declaration as
each library constant it prints as and every name it mentions resolves to one declaration across
the whole image. In decision 4, the `_unsafe_rec` Lean adds for a safe recursive definition is left
out of the canonical export; a `partial def`'s `_unsafe_rec` is still refused, and a `partial def`
sent without that line is read as a plain opaque.

**Preconditions.** AGENTS.md principle 1 made an entry public only after "a sandboxed build, an
export of the compiled environment, a replay through every kernel QED runs, and an axiom check". On
this path QED builds nothing: the submitter sends the export. Every entry this record makes public,
and every lookup that finds one, needs principle 1 amended. The owner decided that amendment on 19
Dec 2026: "yes, we must not rely on compilation but we still run checks. i understand that makes
all the difference to have QED scalable". AGENTS.md carries it with this record's acceptance, as
one wording with ADR 0058's sentence on the library (question 1 of "For the owner"). This record
also rests on ADR 0058, which has no accepted text yet. Work 2 to 12 wait for the owner's
acceptance of ADR 0058.

**The library is taken as given.** The owner decided on 19 Dec 2026 that Formal Conjectures and
Mathlib can be trusted as given ("we can trust them. no need to re verify them"). ADR 0058 (pending,
branch `feat/library-given`) takes the library image that QED builds from pinned sources as given,
as the toolchain's compiled modules already are: runs list without a sealed replay set, and no
replay holds jobs. In this record the library is therefore the pinned library image, taken as
given. Library constants rest on QED's own build of the pinned sources, which Lean's kernel checked
at build time; QED's counted kernels do not check them again (ADR 0058). The submission's
declarations and every registry entry are checked by QED's counted kernels (decision 5).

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
  11); decision 6's verdict rule (decision 5); decision 1's cap of 4 checks in flight per account,
  which for this kind is a setting per account (decision 10); decision 1's fallback to "the
  existing path": for this kind a check that does not fit runs on the batch path of decision 12, a
  check over its account's cap waits as `queued` for at most 60 s instead of falling back, and
  every run keeps 30 s of kernel CPU unless the request opted in under its account's budget
  (decisions 1 and 4); decision 5's key of the library name table, the image's sealed replay
  (ADR 0048), which becomes the image's digest (decision 2), as ADR 0058 (pending) requires;
  decision 7's key, and its rule that reuse starts again at every release, for the kernel results
  of entries (decision 6).
- ADR 0025 decision 3, which reuses whole results under the resolved key. Decision 6 adds reuse of
  kernel results per declaration across verifier releases, in a sealed run of its own.

ADR 0052 decision 8 ("New runs use it") holds unchanged: a successor's new kernel serves new runs,
and entries made before it count there as listings do (decisions 6 and 13). Across a link that
changes the image, entries follow ADR 0052 decision 7, which sends such a link to path 3, a
re-check (decision 6).

## Context

**The goal.** The owner set it on 19 Dec 2026. QED must become the backend of Left to Solve
(lefttosolve.com). It must verify everything Left to Solve verified before: a cohort of 66,260
Formal Conjectures pairs in environment `v4.33.1-fc-9097e2f9`. It must then handle Left to Solve's
traffic "and even much faster than that (say 100x)", while staying "independent and bigger than
that". The same day the owner set 3 hours as the target for checking all 66,260 pairs. Ten minutes
would need about 150 cpx52 nodes under ADR 0055's single-use sandboxes (decision 10), so the owner
accepted 3 hours. On the same evening the owner said that Left to Solve will move off GitHub runners
and send compiled exports to qedsquare.com, with QED feeding Left to Solve's profiles. That makes
this path Left to Solve's main one.

**The direction.** The owner's words, 19 Dec 2026: "we don't need compilation but only verification
and once verified can add it to our registry again and use the registry as lookup for future
verifications as well". Answering question 2 the same day, the owner added: "QED is a verification
service, not a compilation service and has always been so".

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

**Private trial, 21 December 2026.** The owner authorized a trial before the comparison
cohort is complete. For this trial alone the worker and web service may name
`v4.33.1-fc-9097e2f9` with one or two explicit `QED_FC_QUALIFICATION_OWNERS` account IDs.
The runtime rejects missing or invalid IDs. Only fresh private submissions by these accounts
may run. Each still goes through both counted kernels and sealing. This exception does not
qualify public listings, other accounts or other environments. Remove the export settings to
end the trial. A trial measurement cannot satisfy the public rollout criteria in Work 10.

**Account verification, 21 December 2026.** The owner authorized general
access to standalone checks for all accounts. This is a separate service
contract from admission to the public registry. It accepts Lean 4.33.1
delta exports of modules importing only Init, with no supplied resolution
or target. Web and worker both require the explicit accounts-init-v1 mode.
The default remains closed. Both counted kernels must accept. Every check
is fresh and its verdict is private to the account. There is no publication,
registration, reuse, batch fallback or extension of kernel time for this
mode. Busy pools give no verdict. The 1,000-pair gate below still applies
to the wider registry path. This mode makes no latency guarantee.

**Account verification with Mathlib, 26 December 2026.** QED's owner approved
it after three independent reviews of stubbi/qed#412 and measurements of the
deployed images on real proofs. A second mode, accounts-library-v1, takes the same checks for modules whose
only import is Mathlib as well, with larger exports (operations.md has the
figures). Everything else in the paragraph above holds. A warm slot has then
imported all of Mathlib before the request comes, and it still equals the
submission's closure exactly: a module with any other import is refused, not
checked against a larger environment. The default remains closed: web and
worker both have to name the mode.

**General availability.** QED takes this kind only in the environments that the setting
`QED_EXPORT_CHECKS` names. Outside the private trial and standalone account checks it names none until the Qualification gate passes (Work 10). Any other
submission of this kind is refused with the code `export_checks_off` and the compile path as its
next step, and no run or entry is made.

Initial limits. The figures without a source are chosen here, and Work 1's measurement of the
cohort's delta exports sets them again:

| Limit | Value |
| --- | --- |
| Export | 16 MiB, at most 1 MiB a line, at most 20,000 new declarations, at most 256 imports (chosen here) |
| Registry closure | the export's caps for the export and every registry module of its transitive closure together: 16 MiB of canonical lines, 20,000 declarations, 256 registry modules, summed at intake from the sizes each registry module records (decision 6) |
| Source | 256 KiB under ADR 0055. The owner approved up to 512 KiB on 21 December 2026 for fresh private qualification checks in `v4.33.1-fc-9097e2f9` only. Both intake and worker must list the authenticated account in `QED_FC_QUALIFICATION_OWNERS`. Upload quotas and body limits still apply. |
| Reader | the analysis child of stubbi/qed#318: its address space, 1 GiB by default (`QED_ANALYSIS_MEMORY_MIB`), and 5 s of CPU (chosen here) |
| Counted kernel, every run of this kind | 30 s of CPU per kernel, in the lane and on the batch path, ADR 0055's tier limit (decision 4) |
| Counted kernel, with `kernel_time: "batch"` | the step limit, 1,800 s, on the batch path, charged past 30 s to the account's kernel-CPU budget (decisions 4 and 12) |
| Checks in flight | a setting per account, 4 by default as ADR 0055 allows (decision 10); a check over it waits as `queued` for at most 60 s (chosen here) |
| Requests | per account, in `account_limits`, the same for every account until QED's owner raises one: 600 check requests a minute, 1 GiB of uploads a day (sources and stopped uploads included), one upload at a time (`export_uploads_at_once`), each at least 256 KiB every 5 s; a token is required |

Three surfaces take it, with the same rules and errors that give a code, a message and a next step:

- REST: `PUT /api/v1/exports/{sha256}` streams the export, then `POST /api/v1/checks` asks for its
  check; `GET /api/v1/checks`, `/checks/{id}` and `/checks/{id}/events` read checks. The same item,
  `kind: "export"`, goes in `POST /api/v1/verification-batches`.
- MCP: `check_export` takes the same input, the export inline (at most 1 MiB) or by its upload's
  SHA-256, and `get_check` reads the check. Their descriptions say when an agent sends an export
  and when a source (`push_native_draft`).

Amended 19 Dec 2026 (stubbi/qed#357): this record first named the drafts endpoint with
`kind: "export"` and `push_native_draft`. A 16 MiB export must stream on its own rather than sit
inside a JSON body, and a check belongs to no project, so intake has its own routes and tools. The
rules and errors are the ones above. Intake also checks that the namespace is the account's
(`namespace_not_owned`), and holds each account to its uploads at once, its bytes a day and its
check requests a minute, which QED's owner can raise for one account.
- CLI: `qed push --check FILE.lean` builds the file in the user's Lake project, runs
  `qed-export --delta` there, looks up the registry modules of its imports by name (decision 6), and
  sends export, source, module name, environment and target. It prints the verdict.

A check that fits goes to ADR 0055's interactive lane and streams its answer as server-sent events.
For this kind a check fits when a slot can take it at once: a ready slot of its import set's pool, a
ready generic slot, or room in the lane for a cold slot (decision 5). A check that does not fit, a
batch item, the retry after a fault in the lane and a retry the request asked for run on the batch
path (decision 12). On both, each counted kernel gets 30 s of CPU unless the request opted in under
its account's budget (decision 4).

A check over its account's cap on checks in flight is recorded as `queued` and starts when one of
the account's checks ends. If none ends within 60 s (chosen here), it ends without a run, with the
code `in_flight_cap` and a next step that names the cap and batch items. ADR 0055 decision 1 sends
such a check to the existing path instead; this record amends that for this kind.

### 2. Name resolution

QED's reader (`crates/qed-verify/src/export.rs`) gains a delta mode, in which an expression may name
a constant the export does not declare. Everything else stays: bounded lines and size, sequential
indices, references only to earlier lines, no name declared twice. The reader then writes the
submission's own declarations back in a canonical form, `qed.canonical-export/v1`: one spelling for
each value, and one order of names, levels and expressions (first use, in declaration order), so
that a kernel can write the same bytes again from the terms it added (decision 5, rule 1). Its
sharing rule is its own. `lean4export` shares expressions up to alpha-equivalence, so the binder
names and kinds it holds for a term can be another term's (`pretty.rs`, module comment). The
canonical form writes an expression once and refers to it by index only where the same expression
recurs with the same binder names, binder kinds and metadata, which is Lean's `Expr.equal`. The
client's types for external constants are not in it. The kernels receive that form, never the
submitted bytes, so that two readers never read one file two ways. The attestation names both
SHA-256s. Each entry records the version of the form its lines are in. Every export input reads and
writes each version a stored entry has, and a new version is a change to each counted kernel under
ADR 0052 decision 3's gate.

Every constant the new declarations refer to resolves to exactly one of:

1. a declaration of the environment's pinned library image, taken as given (ADR 0058, pending),
   through ADR 0055's library name table, within the import closure of the library modules the
   submission reaches. ADR 0055's rule applies as written: a name that several modules of that
   closure declare resolves only when their `closure_sha256` values are identical, and a name the
   image has only outside the closure does not resolve;
2. a declaration of the same submission;
3. an entry of a registry module the submission imports, which the submitter may see and which
   counts in the environment the submission is checked in (decision 6).

A name that resolves to none of these, or to two different declarations, refuses the submission and
names the constant. The reader also compares the type the client's export gives each external
constant with what QED holds: a library constant's with the table's type hash, an entry's with the
entry's. A difference refuses the submission as an environment mismatch and names the constant. The
kernels never read those types: they use the library image's and the entries' own. A refusal at
intake is no verdict. The request ends with a reason and a next step, and no run is recorded. The
refusals of `docs/verification.md`, "Refusals", are another thing: they end a run as a fault.

The library name table has no sealed replay to key it any more (ADR 0055 decision 5 keys it on one,
ADR 0048). Here trusted code builds it once per pinned image, keyed on the image's digest alone, as
ADR 0057 has it. The verifier's digest need not be part of the key: the table is stored by its
SHA-256, every attestation of this kind names that SHA-256, and the slot request carries it with
the image's digest (decision 5), so a table that another verifier release built is never taken for
this one.

A submission may only add names. A new name is refused when:

- any module of the library image declares it, inside the submission's closure or outside it (ADR
  0055's shadowing case, as in `QedU2 QedL1`);
- an entry of the submission's closure has it;
- the submission's namespace already binds it to another entry;
- it is a private name (`_private.M.N.…`) whose module part `M` is not the submission's `module`;
- its display name, the name with any private prefix removed as the printer shows it
  (`display_name` in `pretty.rs`), is the display name of a constant of the library image, of an
  entry of the submission's closure, of an entry the namespace binds, or of another new name of the
  submission. Display names are compared with display names. Otherwise an export could declare
  `_private.X.0.Nat.Prime`, which no module declares, and a page would print it as `Nat.Prime`; and
  a new `Nat.foo` would print as the library's `_private.M.0.Nat.foo` does. An honest submission
  that meets such a clash renames its declaration.

  One such clash is allowed (amended 19 Dec 2026, owner accepted): a new private constant that is
  the same declaration as each library constant it prints as, with the same kind, universe
  parameters, type hash and value hash, and every name it mentions a library constant that
  resolves to one declaration across the whole image, not only within the submission's closure.
  Lean realizes some private constants again in each module that needs them, under that module's
  private prefix (a match splitter such as
  `_private.Init.Data.List.Lemmas.0.List.filter.match_1.splitter`, which other modules of `Init`
  realize too, or an equation lemma), and their author cannot rename them. Such a constant prints
  as the library's and is the same declaration, so a page that prints it says nothing false. The
  hashes name the constants a term mentions, so the second condition keeps a page from printing a
  statement about another module's constant of the same name. A definition is accepted on the same
  terms; a constant whose kind differs from the library's is refused. The constant still goes
  through both counted kernels as the submission's own.

An imported entry is refused, and the request names it, when:

- any module of the environment's library image declares its name, unless the entry is marked as a
  copy and is the same as each library theorem of that name (below);
- its registry module is recorded under another Lean module name than the header imports;
- its stored lines no longer hash to its `entry_sha256`;
- it does not count in the environment the submission is checked in (decision 6). The code is
  `entry_not_counted`, and the response names the reason: a defect record and the re-check's place
  in the queue, a failed re-check, a library constant it names whose `closure_sha256` changed, or an
  entry it rests on.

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

**Private qualification exception, 20 December 2026.** A fresh private check in
`v4.33.1-fc-9097e2f9` may also target a named reduction hypothesis such as
`OMA.R_example.H1` from `OMAReductions.R_example`. The API and worker both require its owner
in `QED_FC_QUALIFICATION_OWNERS`, a comma-separated list of up to two qualification account
UUIDs. Leave it unset outside qualification. The name only identifies a candidate. The reader
requires a sealed, safe definition of type `Prop` in the resolved imports. The proof must state
that exact constant with the same universe parameters and dependency closure. Proving `Prop`,
using an unfolded expression or changing the definition does not qualify. Both counted kernels
must accept the entire input. This exception grants no public listing or proof reuse.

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
  `instance : OfNat Nat 2 := ⟨1⟩` would print a statement as `1 = 2`. Binder kinds decide which
  arguments are hidden. A library constant's come from the name table and an imported entry's
  from the entry's stored lines, never from the client's export: `type_sha256` leaves binder kinds
  out, so the type check of decision 2 would not catch a client that marks an explicit argument
  implicit. Today the printer reads them from the export's types (`binder_infos` in `pretty.rs`),
  and Work 3 changes that;
- every constant the statement uses, with where it resolved, each linked: a module of the library
  image, marked as taken as given, or an entry and its namespace, marked as checked by QED's
  counted kernels. A definition of the same submission or of an entry is marked as such and
  shown with its value, since a statement about it says something about that definition only;
- its axioms, the counted kernels that accepted it, the environment, the date of the run;
- the source as submitted (decision 7).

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

Lean also adds `X._unsafe_rec`, with `partial` safety, for its compiler alone when it defines a safe
`X` by recursion (`Init.Data.List.Lemmas` has `List.foldlRecOn._unsafe_rec`). Amended 19 Dec 2026,
owner accepted: when `X` is a safe definition and no kept declaration mentions `X._unsafe_rec`, the
reader leaves it out of the canonical export, and the reading names it; no kernel, entry or page
sees it. `X` itself goes to both counted kernels as a safe definition. The `_unsafe_rec` of a
`partial def`, whose `X` is an opaque, is still refused. A `partial def` sent without that line is
read as the plain opaque it then is: both kernels check its value against its type, and no kernel
unfolds an opaque, so the refusal of `partial` rests on the line being there, and soundness does
not.

This is stricter than the listing rule, which lists a result that rests on other axioms as
conditional (`docs/verification.md`, "Listing"). This path gives verified results only. The error
names the declaration and the axiom, and its next step is the compile path for a source that needs
more (decision 9).

**Kernel time.** A proof by `decide` makes the kernel evaluate, and a few lines can keep it busy for
minutes. Lean's kernel bounds nothing when it replays, and QED runs lean4lean with fuel that
outlasts the step limit (ADR 0050). So every counted kernel process of a run of this kind gets 30 s
of CPU, enforced from outside its sandbox: in the lane, and on the batch path for a batch item, a
check that does not fit the lane and the retry after a fault. A kernel that reaches it is killed,
and the run ends in a fault with the code `kernel_time_limit`, whose next step names
`kernel_time: "batch"`.

Only a request with `kernel_time: "batch"` gets more, and only from its account's monthly
kernel-CPU budget, a setting per account, 0 hours by default (owner question 6). Such a request
runs on the batch path (decision 12) at batch priority: a check whose kernel reached 30 s in the
lane runs there once more, and a batch item runs there from the start. Each of its kernels may then
take the step limit, 1,800 s. When it starts, retries included, it reserves 2 × 1,770 s from the
budget, both kernels to the step limit past their first 30 s, and it starts only if the budget has
that much left. Otherwise it is refused with the date the budget renews. When it ends, the budget
is charged with every kernel-second past the first 30 s of each kernel, and the rest of the
reservation returns. Runs at once therefore never overdraw the budget. A kernel that reaches the
step limit ends in a fault: no verdict, never a rejection, never a pass.

A kernel that runs out of its slot's memory is a fault. The check then runs once more on the batch
path with the step memory and the same CPU limit: 30 s, or the step limit for a request with the
opt-in and budget. A second fault ends the run in a fault.

The advisory kernels of decision 10 get the same 30 s of CPU each, on every path and with or
without the opt-in, which buys counted kernel time only. An advisory kernel that reaches it ends in
a fault, as an advisory kernel's fault does today.

So without the opt-in every kernel of a run, counted or advisory, holds at most 30 s of CPU, and at
most twice when its first try faulted, wherever the run goes. In the lane,
the cap on checks in flight and ADR 0055's token bucket bound how many runs it starts; on the batch
path its items wait their turn in the batch queue. Without the opt-in and a budget the owner
granted, a few lines of `decide` cost each kernel 30 s, at most twice.

An entry made by a run whose kernels took more than 30 s records each kernel's CPU and is marked
as such. Its inductive blocks go through the kernel again in every submission that imports it
(decision 5, rule 3), under that submission's own limit. An importer whose kernels reach 30 s
faults with `kernel_time_limit` like any other, and the response names the marked entries in its
closure. A successor's re-checks of a marked entry are strengthen runs in spare room like any
other (decision 13), so they never take a turn from a user's request.

### 5. Kernels

The counted kernels of the environment's profile check the new declarations: the kernels built for
its toolchain (ADR 0052, decision 3). For `v4.33.1-fc-9097e2f9` that is `qed-leanchecker` and
`qed-lean4lean` (`8a3735a`). Each runs in a sandbox of its own, in a pod of its own. A profile
serves this kind only when each of its counted kernels has the export input below and passed its
gate, and only while no active `may_accept` defect record affects its counted kernels, its
verifier's trusted side or its image (ADR 0052, decision 6). That covers a defect with no fix yet
and a record against a successor's own new build. While such a record is active, a submission in
that environment is refused at intake with the code `environment_defect`, which names the record;
once a fix serves as a successor, the next step names it. A submission that names an earlier link
of the chain is refused the same way while the newest link is under such a record. It does not go
back to the earlier link, which has stopped serving this kind (decision 13) and whose kernels never
checked the entries made since. Until a fix serves, this kind is off for that chain, and the next
step also names the compile path.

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
- At the lease the worker writes one framed request (ADR 0055, decision 3): the library image's
  digest and the name table's SHA-256; the canonical export, its form's version and its SHA-256;
  the header's library modules; and for every registry module in the closure its hash, its Lean
  module name, its imports (library modules by name, registry modules by hash) and the canonical
  lines of its entries with their hashes. The slot computes the closure from the header and those
  imports, and each registry module's hash from its fields. It exits non-zero unless the image
  digest and the table's SHA-256 are the ones its pool was made with, the closure is the one it
  finalized, every hash matches, and every registry module the header imports is in the request
  under the name the header gives, as ADR 0055 decision 5 step 3's slot checks the headers it
  receives. It then adds the entries, parses the new declarations and adds each through its
  kernel, under the rules below. It exits 0 only when its kernel accepted every new declaration and
  every rule held.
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

**Entries enter without a check, except their inductive blocks.** Each imported entry counts in the
environment the submission is checked in (decision 6): every counted kernel of the profile it was
made under accepted it, with the binary that profile names, in its own closure, and no active
`may_accept` record affects those binaries. That closure is part of this environment. No name binds
twice here (decision 2, and rule 4 above), and the image declares no entry's name except a copy's
(decision 2). Adding constants under new names does not change whether a declaration type-checks,
so the entry's verdict holds here. Its inductive blocks go through the kernel under rule 3.

**What rests on what.** The library part of the environment is the pinned library image, taken as
given (ADR 0058, pending). Library constants rest on QED's own build of the pinned sources, which
Lean's kernel checked at build time; QED's counted kernels do not check them again (ADR 0058). The
submission's declarations and every registry entry are checked by QED's counted kernels, under the
rules above. Every attestation of this kind has a field `library` that says so: the image's
digest, the name table's SHA-256, and the basis `given`, never a replay. A page and the API keep
the two apart as decision 3 says.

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
same way, as in ADR 0055 decision 5 step 5. They run before every listing (decision 10, owner
question 4).

### 6. Registry entries

When every counted kernel of a run exits 0, each of its new declarations becomes an entry. An entry
exists once its run is sealed: nothing is reused from an unsealed run (ADR 0055, decision 7).

- **Key.** `entry_sha256`, the SHA-256 of canonical JSON `qed.entry/v1`: the environment id, the
  declaration's kind, name, universe parameters, type, value (for definitions, theorems and opaques)
  and inductive block, and every constant it refers to as resolved. A library constant enters as its
  module, name and `closure_sha256`, an entry as its `entry_sha256`, a declaration of the same
  submission as its own key. A mutual block is hashed as one, as `closure_sha256` hashes one.
- **Record.** The counted kernels that accepted it (name, binary SHA-256, `qed.kernel-build/v1`
  identity, parser, verdict, CPU), the verifier, the library image's digest and the name table, the
  version of the canonical form its lines are in, the run and its attestation, its axioms,
  `closure_sha256` and `statement_sha256`, its owner, visibility and namespace.
- **Modules.** A run's entries form a registry module: its environment, its Lean module name (the
  `module` field of decision 1), its imports, its entries in order, and its hash
  (`qed.registry-module/v1`). It also records its size (bytes of canonical lines, lines,
  declarations) and the same sums over its transitive closure, which decision 1's closure limit
  reads at intake. Later submissions import registry modules by hash, under the name the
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

**Counting and re-checks** follow ADR 0052. An entry belongs to the environment it was made in. It
counts there and in every later link of that environment's chain (ADR 0052 decision 7's
successors) while:

- every counted kernel of the profile it was made under accepted it, with the binary that profile
  names, or the kernels of a later link accepted it in a re-check;
- no active `may_accept` defect record affects a binary that accepted it, the verifier's trusted
  side that judged it, or its image (ADR 0052, decision 6);
- no counted kernel of a later link rejected it in a re-check;
- in a link whose image differs from the one it was made with, every library constant its key
  names (decision 6, "Key") has the same `closure_sha256` in that link's image, and decision 2's
  rules hold against that image. Both are checked from stored data, without a kernel. A
  definition's `closure_sha256` covers its value, so an entry `X : Lib.c = 1 := rfl` made where
  `Lib.c := 1` does not count where `Lib.c := 2`. Such an entry is `entry_not_counted` there until
  that link's kernels re-check it. This matches ADR 0052 decision 7, which sends a run across a
  link that changed the image to path 3, a re-check, and never carries its verdict over;
- every entry it imports counts there.

This is how ADR 0052 decision 8 keeps a listing when a new kernel arrives: the entries of E count in
its successor S without a run while the image stays the same. Re-checks then add evidence. When S
adds or changes a counted kernel, ADR 0052 decision 8's strengthen pass runs S's new kernels over
E's registry modules at the lowest priority, in spare room, each module in its own closure in S,
its entries in order as its run checked them, in dependency order, from stored lines. That is ADR
0052 decision 7's path 2, kernels only, and here its input is always kept: the lines are the
entries. The library image is not replayed (ADR 0058, pending). Where S's image differs, the same
re-check is what lets an entry whose library constants changed count again, and it runs as
`recheck` work in ADR 0052 decision 7's order.

**When an entry stops counting**, every entry and every run whose closure held it stops counting
with it, and `relist` takes their listings back, as ADR 0052 decision 6 does for runs that named an
affected library replay. That holds whatever stopped it: a `may_accept` record, a rejection by a
kernel of a later link, or a changed library constant. A pair made in S that imported an entry of
E therefore loses its listing when a record names only E's binary. The listings become
`rechecking` while the entries they rest on wait for a re-check and `unchecked` while no fix
exists, and they list again when those entries count again. A rejection also fires an alert, as
ADR 0052 decision 8 has it. Re-checks under a `may_accept` record are `may_accept` work, which ADR
0052 decision 7 runs first and goes on with after the monthly budget is spent. A submission that
imports an entry that does not count is refused at intake with `entry_not_counted` (decision 2), so
nothing waits for a re-check. The trusted checks of decisions 2 to 4 run again over an entry under
each verifier release that first uses it, from stored data and without a kernel, and are recorded
per verifier digest. Only kernel verdicts carry across releases.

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
  the environment it is checked in, under the rule above. The answer is a run of its own, sealed,
  whose attestation names
  each reused entry, the run whose kernels accepted it, and those kernel results by
  `qed.kernel-build/v1` digest and binary SHA-256, as ADR 0052 decision 8's strengthen run names
  the results it reuses. It makes no new entry. It binds the submission's names in its namespace to
  the existing entries, and its registry module lists them.

Known declarations amend ADR 0025 decision 3, which reuses only a whole result under its resolved
key, and ADR 0055 decision 7, under which reuse starts again at every release. Here kernel results
carry across verifier releases, since they are bound to kernel binaries and the trusted checks run
again under the current verifier. Requests with `fresh: true` and sweeps take neither kind of reuse.

Only runs of this kind make entries, so every entry's lines are lines both counted kernels read
under rules 1 to 4. The compile path is not extended to make them (decision 9).

### 7. Source and listings (owner question 2)

The amendment of principle 1 (owner question 1) is what lets entries of this path be public. The
verdict is about the term, and the statement on the page is the one QED prints from the export
(decision 3). The owner decided on 19 Dec 2026 that the page shows the source (owner question 2):

- A public page shows the submitter's source as submitted. QED does not compile it: there is no
  compile in spare room and no mark that a later compile adds.
- As principle 1 says, the page says which of the two the export was, and says that QED compiled a
  source only when QED built that exact source. An entry of this path comes from the submitter's
  export, so its page never says that QED compiled its source.
- Any account can import a public entry as soon as it is listed. An importer compiles its own proof
  against the entry's source, under the Lean module name the registry module records (ADR 0057,
  proposed, "Entries"), and the page and the API give that source. QED checks the importer against
  the entry's stored lines, never against the source (decision 5). A source that does not give the
  entry's declarations can cost an importer a refusal or a fail, never a wrong pass: a type that
  differs is refused at intake as an environment mismatch (decision 2), and a proof that relied on
  another value fails in the counted kernels.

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

Decided (owner question 3): (a), runsc (gVisor) as today. (c) is rejected for checks of several
accounts, since ADR 0046 accepted nested sandboxes only for one account's private items. Work 1
measures the refill CPU on a Lean node. If it binds (decision 10), (b) needs an ADR of its own with
the second reviewer.

### 9. Where compiling stays

QED is a verification service (Context). Its existing compile path stays only for what already uses
it, and this record does not extend it:

- **The /learn course.** People type source in the browser. ADR 0055's warm build sandboxes and its
  steps for a course file stay.
- **Clients that send only source.** They keep the compile path, at its cost.
- **Sources this path refuses** for axioms or unsafe declarations (decision 4) take the compile path
  and today's listing rules.

**The backfill.** Left to Solve's 66,260 pairs and the cohort's 61,844 distinct challenge module
keys (ADR 0046) come to this path as submissions of this kind (Work 11). Their exports may come from
a compile outside QED's verification service. Each challenge module becomes a registry module once,
with its statement entries, and the solutions' checked declarations become entries. Their pages
show the source as submitted (decision 7).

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
  requests an hour make up to 46,300 checks, about 103 cores: about 10 nodes at full use and 16 at
  60%.
- **The owner's 3 hours for all 66,260 pairs** (19 Dec 2026). With their 61,844 challenge modules
  that is 128,104 checks, about 42,700 an hour. At 8 s that is about 95 cores: 9 nodes at full use
  and 15 at 60%, within 16. These figures leave the advisory kernels out; under option (a) below
  they add about 37 s a check. In ten minutes the same checks need about 1,710 cores, about 152
  cpx52 nodes, which is why the owner accepted 3 hours. The backfill of decision 9 takes this path,
  so these are its figures. They leave out the compile that makes its exports, which may run
  outside QED's verification service.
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
0.69 s target below that is 4.6 and 8.9 in flight on average, before any spread in time, against a
cap of 4. So for this kind the cap is a setting per account, 4 by default, and the owner sets a
client's cap. The owner decided this on 19 Dec 2026.

**Advisory kernels (owner question 4).** The five v4.36 export kernels cost about 21 s of CPU per
pair on the runners (ADR 0055: 4.2 s each), about 37 s on cpx52. Today's 240 pull requests an hour
make up to 463 checks with challenges, which need 2.5 to 4.8 cores for them. At 100x, 24,000 to
46,300 checks need about 250 to 480 cores, more than the pool. The comparator is not
measured. The requester's answer comes from the counted kernels in every option (decision 5, "The
answer before the seal"). Every option needs the principle 1 amendment of owner question 1. The
options:

- (a) every check gets the advisory kernels before its seal and listing, as ADR 0055 has it. They
  read a closure export that trusted code assembles from the library's closure export for the
  check's import set (decision 5). QED makes none today. For the measured pair's set one is about
  34 MB and 4.9 s of CPU on the runners (ADR 0055), once per import set, and Work 12 makes and
  stores them. Until ADR 0053 covers tier runs the answer waits for the seal (decision 5), so under
  (a) every answer also waits for the advisory kernels: at least one kernel's 4.2 s on the runners,
  against the 0.69 s target. Each advisory kernel has decision 4's 30 s of CPU. A check that
  imports all of Mathlib would have them check Mathlib's whole closure, which ADR 0048's replay of
  the image puts at 16 to 38 hours, so they fault, and under (a) such a check is never listed. Near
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

Decided (owner question 4): (a) now, since today's traffic needs 2.5 to 4.8 cores for them. ADR 0046
recorded that the owner did not approve counted kernels alone for the cohort, and (a) changes
nothing there. When the oldest run with a counted result and no seal is more than an hour old, QED
switches to (d), each advisory kernel once its change has passed ADR 0052 decision 3's gate. (b)
and (c) are not used.

**Targets.** For a check in the lane with a ready slot, in times on the runners, provisional until
Work 1 and the steps that measure them. On cpx52 the CPU-bound phases take about 1.7 times as long
(ADR 0055 decision 8's model).

| Phase | Basis | p50 |
| --- | --- | ---: |
| API, limits, staging | estimate | 10 ms |
| Reader, resolution, axioms, pinning | not measured, the estimate of the capacity table above | 100 ms |
| Lease, request written to both slots | ADR 0055 | 30 ms |
| Both kernels, export parse and check, at once | 0.02 to 0.2 s measured beyond import | 0.3 s |
| Exits seen by the worker | with `EventedPLEG`, ADR 0055 | 150 ms |
| Journal of the counted path in the staging bucket, before the answer | not measured, ADR 0055's estimate | 80 ms |
| Record and answer | ADR 0055 | 20 ms |
| **Total** | | **about 0.69 s** |

A ready slot for a check's exact import set exists only where a pool serves that set. How many
distinct import sets the cohort's 66,260 pairs and their challenge modules have is not known: ADR
0046 counted 56,365 distinct challenge sets, which is another count. Work 1 counts the import sets.
A check whose set has no pool takes a generic slot, whose finalize time is not measured, or a cold
slot that imports after the lease (about 2 s under gVisor for the measured pair's modules). Until
ADR 0053 covers tier runs the answer waits for the seal (decision 5), and with option (a) of the
advisory kernels the seal waits for them. The total above holds only once ADR 0053 covers tier
runs. A repeated private request answered from #325's table took 3.8 ms at p50 in CI against
Postgres (Context). Elaboration moves to the client, where Left to Solve's CI runs it now.

**Bars for Work 10.** Work 10 measures these targets in production, on cpx52, for its 1,000 cohort
pairs in the lane with ready slots, and holds them as bars:

- the p50 time from request to counted result at most 0.97 s: the 0.69 s above, with its CPU-bound
  phases (the reader and the kernels, 0.4 s) at 1.7 times. Once ADR 0053 covers tier runs that is
  the answer's time; until then the answer waits for the seal, and Work 10 records that time too;
- the CPU per check at most decision 10's 8 s on cpx52, which keeps the owner's 3 hours for all
  66,260 pairs within 16 nodes (below).

A miss keeps the environment out of `QED_EXPORT_CHECKS`. This record's figures are then revised,
and the gate runs again.

### 11. What changes in ADR 0055's Work list

| ADR 0055 Work | After this decision |
| --- | --- |
| 1. The interactive lane | Stays. Declaration submissions use it. Its fallback for this kind is the batch path (decision 12). |
| 2. Reuse of sealed results (#325) | Stays. It answers repeated declaration submissions under the key of decision 6; entries add reuse per declaration (decision 6). |
| 3. Measure on one Lean node | Stays, with Work 1 here. |
| 4. `qed-verify slot`, the allocator, the attach channel | Stays. Kernel slots use them. |
| 5. Slot modes of the counted kernels, the delta export, the name table | Stays. The counted kernels gain an export input, in slot mode and as a step command (decision 5). The delta export also ships to clients in the CLI. The name table gains each constant's type hash and binder kinds, and each theorem's value hash, and is keyed on the image's digest (decision 2). |
| 6. Images and pools per hot public challenge; the counted result | The counted result and its journal stay. Images and build pools per challenge are needed only for /learn and source-only clients. Statement entries take a challenge's place on this path. |

Warm build sandboxes (ADR 0055 decision 2, and decision 5 steps 1 and 2 for a pair) are needed only
for /learn and for clients that send only source.

### 12. The batch path

ADR 0055 sends a check that leaves the lane to "the existing path", a run of step Jobs (ADR 0024).
This kind has no such path today, so this decision makes one. It takes batch items of this kind,
checks that do not fit the lane (decision 1), the retry after a fault in the lane, and retries of
kernel time that a request asked for (decision 4). Each counted kernel on it gets 30 s of CPU unless
the request opted in under its account's budget (decision 4).

A batch run is a run of step Jobs at batch priority, on the existing executor:

1. The reader runs in the worker's analysis child (#318), as for the lane. A refusal ends the
   request at intake, before any Job.
2. Each counted kernel is a step Job of its own under gVisor, with the step memory and decision 4's
   CPU limit: 30 s, or the step limit of 1,800 s for a request with the opt-in and budget. Its
   command is the kernel's export input as a one-shot command: it imports exactly the closure the
   header names from the mounted library image, reads the same request a slot reads (decision 5)
   from a file a `collect` Job copies onto the run's volume, and adds under rules 1 to 4. The code
   is the slot mode's; only where the import happens and where the request comes from differ.
3. The advisory steps run on the assembled closure export, as the export kernels run today, each
   with decision 4's 30 s of CPU.
4. `analyze` and `seal` run in the worker.

A batch run of this kind has no build step and no export step. The attestation names the path. A
batch run's verdict rule is the lane's (decision 5, Independence), and Qualification requires the
same verdicts from both.

The backfill (decision 9) is made of runs of this kind, under decision 4's kernel time. The compile
path is not changed for it.

### 13. A kernel change does not hold entries back

When a successor S of an environment E adds or changes a counted kernel (ADR 0052, decisions 7 and
8), the new kernel passes ADR 0052 decision 3's gate and this record's Qualification before S
serves. Round 1 found that a submission would then wait 16 to 38 hours for S's library replay (ADR
0048, decisions 7 and 9). Under ADR 0058 (pending) the library image is taken as given, so no
replay holds jobs and that wait is gone.

Round 2 found the cost of making each entry wait for S's re-check. At 100x a month adds about 33
million registry modules: 24,000 pull requests an hour, up to 1.93 modules each (decision 10), 720
hours. Re-checks run per registry module (decision 6). Re-checking each with both kernels at
decision 10's 8 s takes about 74,000 core-hours. One changed kernel, a refill import and the check
at about 3.9 s on cpx52 (3.55 s and 0.3 s for the pod, decision 10), takes about 36,000 core-hours
per month of entries. Both are lower bounds: they use the measured pair's small closure, and a
module that imports all of Mathlib costs about 31 s for both kernels (decision 10). The 180
allocatable vCPU of 16 cpx52 give about 130,000 core-hours a month. Re-checks run in spare room
within a monthly budget and never take a turn from a user's request (ADR 0052, decision 7), so a
gate on them could keep E serving for months, beside S, with both sets of pools. So:

- S takes this kind as soon as it serves, and new runs use it, as ADR 0052 decision 8 says. A
  submission that names E is checked in the newest link of E's chain that serves this kind, and its
  attestation names that link.
- E's entries count in S under decision 6's rule, as ADR 0052 decision 8 keeps listings. S's
  re-checks of them are strengthen runs in spare room. They add evidence and hold nothing back. A
  rejection by S's kernel takes an entry back, with every entry and run whose closure held it.
- Where S's image differs from E's, an entry whose key names a library constant with another
  `closure_sha256` in S's image counts in S only after S's kernels re-check it (decision 6), as ADR
  0052 decision 7 sends such a link to path 3. Until then it is `entry_not_counted` in S.
- E stops serving this kind when S serves. Its pools drain and S's fill, since ADR 0055 decision 2's
  pool identity names the kernel profile.
- A `may_accept` record stops each profile it affects from serving this kind (decision 5) and takes
  back the entries it affects, with every entry and run whose closure held one (decision 6). A
  submission that imports one is refused with `entry_not_counted`, naming it and its re-check's
  place in the queue. While a record keeps the newest link from serving, a submission that names
  an earlier link is refused with `environment_defect` too (decision 5). Nothing waits.

A submission is therefore checked in one environment, and every entry it imports counts there or
refuses it. There is no mixed case of an entry that counts only in E beside one made in S.

## What the trust model keeps

- Every verdict comes from QED's counted kernels, each in a sandbox of its own, used once. The
  client's compiler, exporter and kernels decide nothing.
- The trusted side reads exports, exit codes and hashes it computed (ADR 0003, decision 1). The
  export now comes from the submitter. Its bytes were untrusted before too.
- Each counted kernel reads the canonical form QED's reader wrote, with a parser that shares no code
  with the other counted kernel's, and must write it back byte for byte. Constructors and recursors
  are always the ones the kernel generated.
- Library declarations are taken as given (ADR 0058, pending). Library constants rest on QED's own
  build of the pinned sources, which Lean's kernel checked at build time; QED's counted kernels do
  not check them again (ADR 0058). Every attestation of this kind names the image by digest with
  the basis `given` (decision 5). An entry rests on the counted kernel binaries that accepted it,
  on no active `may_accept` record against them, on the same `closure_sha256` for every library
  constant it names, or else a re-check in that image, and on re-checks as evidence when kernels
  change (decisions 6 and 13). When an entry stops counting, so does everything whose closure held
  it.
- A private input answers its owner only, and no public result rests on it (ADR 0025, decision 3).
- A page says that QED compiled a source only when QED built that exact source (decision 7).

## For the owner

The owner decided all seven questions on 19 Dec 2026 and accepted this record. Each question keeps
the options and costs it stated, followed by the owner's answer.

1. **Amend AGENTS.md principle 1. Decided on 19 Dec 2026.** This is the precondition of the whole
   record. Before, it read: "An entry is public only after a QED verification passed: a sandboxed
   build, an export of the compiled environment, a replay through every kernel QED runs, and an
   axiom check." The decided wording:

   > 1. **Only what we verified.** An entry is public only after a QED verification passed: an
   >    export of its declarations, made by a sandboxed build of the source or sent by the
   >    submitter and resolved against the pinned library image and the registry; a replay
   >    through every kernel QED runs; and an axiom check. A page says which of the two the export
   >    was, and says that QED compiled a source only when QED built that exact source. Anything
   >    else (queued, failed, imported claims) is labelled as such and is never indexed by search
   >    engines.

   The owner's answer: "yes, we must not rely on compilation but we still run checks. i understand
   that makes all the difference to have QED scalable". The alternative was to leave principle 1 as
   it is, so that this path answered private checks only. AGENTS.md carries this wording with ADR
   0058's sentence on the library as its last sentence: "Library constants rest on QED's own build
   of the pinned sources, which Lean's kernel checked at build time; QED's counted kernels do not
   check them again (ADR 0058)."
2. **Decision 7, how a listing shows the source. Decided on 19 Dec 2026: show it.** The options were
   A: QED compiles the source before listing; B: the source as the author's, with a mark of its
   own; C: no source. The recommendation was C on public pages, upgraded to A's mark with the source
   shown once a compile in spare room of that exact source (by SHA-256) gave the same entries, and B
   only in the submitting account's own signed-in view. Its cost: under C no other account could
   import a public entry until its page showed the source, since an importer compiles against it
   (ADR 0057, "Entries"). The owner's answer: "show it. no need to assume different from here. we
   must not assume anywhere that QED has to compile. we assumed we compile before because i didn't
   know better. QED is a verification service, not a compilation service and has always been so".
   So a public page shows the submitter's source as submitted, with no compile in spare room and no
   upgrade mark, and never says that QED compiled it. Any account can import a public entry at
   once (decision 7).
3. **Decision 8, the kernels' sandbox. Decided on 19 Dec 2026: (a), runsc (gVisor) as today.** The
   options were (a) runsc as today; (b) runc with a seccomp allowlist; (c) nested process sandboxes
   in one runsc pod per node. (c) is rejected for checks of several accounts (ADR 0046). (b) is
   considered only after Work 1 measures refill CPU on a Lean node, in an ADR of its own with the
   second reviewer. The cost of (a): a counted kernel's import takes 1.93 s under runsc against
   0.77 s under runc for the measured pair, and 8.84 s against 3.55 s for all of Mathlib (decision
   8). A slot imports before its lease, so that is refill CPU, which is capacity, and adds little to
   the answer's time. The cost of (b): code that took over a kernel process would face the host
   kernel's system calls on the allowlist instead of gVisor.
4. **Decision 10, when the advisory kernels run. Decided on 19 Dec 2026: (a) now, then (d).** The
   options were (a) before every seal and listing; (b) after the seal, in spare room; (c) on a
   sample; (d) loading the library image's closure without checking it and checking only entries
   and the submission. The owner chose (a) now, 2.5 to 4.8 cores at today's traffic. QED switches
   to (d) when the oldest run with a counted result and no seal is more than an hour old, each
   advisory kernel through ADR 0052 decision 3's gate. (b) would have needed principle 1 amended
   further. The costs of (a): a library closure export per import set, about 34 MB and 4.9 s of CPU
   each for the measured pair's set (Work 12), and, until ADR 0053 covers tier runs, an answer that
   waits for the seal and so for the advisory kernels, at least 4.2 s on the runners against the
   0.69 s target. Under (a), checks that import all of Mathlib are never listed: their advisory
   kernels would check Mathlib's whole closure and reach 30 s. Under (a) the owner's 3 hours cover
   the counted results of the 66,260 pairs, not their listings: at about 37 s a check on cpx52, the
   advisory kernels of the pairs and their 61,844 challenge modules need about 4.7 million
   core-seconds, about 7.3 hours of all 180 allocatable vCPU. Listing them within the 3 hours needs
   (d).
5. **Decision 13, a kernel change. Decided on 19 Dec 2026: the first option.** Either the entries
   of E count in its successor S at once, as ADR 0052 decision 8 keeps listings, with S's re-checks
   as evidence in spare room; or each entry counts in S only after S's re-check, and E keeps
   serving, with its own pools beside S's, until every entry is re-checked. The cost of the second:
   about 36,000 core-hours of re-checks per month of entries at 100x for one changed kernel,
   against about 130,000 core-hours a month on 16 cpx52, so E could serve for months. The cost of
   the first: until S's kernel has re-checked an entry, the entry rests on E's kernels alone, as a
   listing does under ADR 0052 decision 8. Under ADR 0058 (pending) there is no library replay to
   wait for in either. The owner chose the first: E's entries count in S at once, with S's
   re-checks as evidence. In a link that changes the image, an entry whose library constants
   changed their `closure_sha256` still waits for S's re-check (decision 6). A `may_accept` record
   takes the entries it affects back at once, with every entry and run whose closure held them.
6. **Decisions 4 and 12, kernel time. Decided on 19 Dec 2026: the opt-in.** Every run of this kind
   gets 30 s of CPU per counted kernel, in the lane and on the batch path (decision 12), batch items
   and retries after a fault included. More than that comes either always, as ADR 0055's fallback
   to the step limit does, or only with the request's opt-in, charged to a monthly kernel-CPU
   budget per account. The owner chose the opt-in: past 30 s only on request, charged to the
   account's monthly kernel-CPU budget, 0 hours by default, which the owner raises per account. The
   cost: a proof that needs more than 30 s of kernel CPU faults for an account without a budget.
   How many of the cohort's proofs do is not measured (Work 1). The backfill takes this path
   (decision 9), so a cohort proof past 30 s needs a budget on the account that sends it.
7. **Decision 10, checks in flight per account. Decided on 19 Dec 2026: a setting per account.**
   Either 4 for every account, as ADR 0055 has it, or a setting per account. The owner chose a
   setting per account for this kind, 4 by default. For a client the owner names, the cap is the
   arrival rate Work 1 measures times the p95 time of a check, doubled. At the 0.69 s target, Left
   to Solve at 100x needs more than 4 on average (4.6), and more than 8 with challenges (8.9). A
   check over the cap waits as `queued` for at most 60 s (decision 1). The cost of 4 for every
   account: Left to Solve, now this path's main client, would queue at 100x, and checks that wait
   past 60 s would end with `in_flight_cap`. The cost of a setting: a client with a cap of about 18
   (8.9 doubled) holds about 36 slot pods at once, two per check, which the quota must make room
   for (decision 10).

## Qualification

ADR 0018's qualification applies, as in ADR 0055. The gate: on 1,000 pairs drawn from the cohort and
on the corpus's good pairs, this path passes exactly what the compile path passes, in the lane and
on the batch path, and every fail of the compile path is a fail or a refusal here. Decision 10's
bars hold, and a miss keeps the environment off (Work 10). The attack corpus
gains these cases, each through this path, each named with the result it expects. Each class names
the Work step that adds its cases with the code they attack; step 10 runs the whole corpus.

- **Shadowing a library name** (steps 3 and 6): an export that declares `Nat.add`; one that declares
  a name a library module outside its closure declares (the shape of `QedU2 QedL1`); one that
  declares a name an imported entry has; two imported registry modules that declare one name; a
  theorem the same as the library's of its name, value included, inside the closure (left out, the
  shape of `QedDupI`) and outside it (checked, an entry marked as a copy); and one with another
  proof (`QedDupT`), refused through the name table's value hash.
- **A name registered ahead of a library release** (steps 4 and 8): an entry `Foo.bar` made in E,
  then a successor S whose image declares `Foo.bar`. Its re-check into S fails decision 2's rules; a
  submission in S that imports it is refused; a slot request that names it makes both counted
  kernels exit non-zero (decision 5, rule 4).
- **A forged inductive block** (steps 4 to 6): a `Bad.rec` line whose rule differs from the recursor
  the kernel generates, and a constructor line that differs from the generated one. Each new, which
  both counted kernels fail, and each as an imported entry whose stored lines carry it and still
  hash to its `entry_sha256`, which both counted kernels fail in the importing submission.
- **A parser that reads otherwise** (step 4): for a projection's index, `let` and `mdata` nodes,
  natural number and string literals, name parts with escapes and universe levels with `imax`, a
  canonical line a kernel's parser reads as another term, which that kernel's writer then fails to
  reproduce (rule 1). Differential fuzzing: terms built in Lean, written with the environment's
  exporter and read by QED's reader, are read from QED's canonical form by each counted kernel's
  parser, which must give back the same `Expr`, binder data included (`Expr.equal`); and for every
  mutated export that QED's reader accepts, each kernel's writer reproduces the canonical form byte
  for byte.
- **Slot-shaped forgeries in export mode** (steps 4 and 6): a header that names a closure other than
  the slot's; a request whose entry lines do not hash to the hashes it names; an `imports` map that
  points an import to a registry module recorded under another Lean module name, or of another
  environment; a request that leaves out a registry module the header imports; a canonical export
  whose SHA-256 differs from the one the request names; a request whose image digest or name table
  SHA-256 is not the one the slot's pool was made with; a request whose registry module imports
  differ from the ones its hash covers.
- **A redefined definition used in the statement** (step 3): a pair whose solution states its
  theorem about its own `Prime` (a fail: the types differ); an export that declares the target's
  definition again (refused); a free-standing theorem about its own definition, which passes and
  whose page marks the definition as the submission's.
- **A misleading printed statement** (steps 3 and 5): a free-standing theorem that uses an imported
  entry's `instance : OfNat Nat 2 := ⟨1⟩`, printed with `@` and every argument; a client export that
  marks a library constant's explicit argument implicit, printed with the name table's binder kinds;
  one that marks an imported entry's explicit argument implicit, printed with the entry's stored
  binder kinds.
- **A private name** (step 3): `_private.X.0.Nat.Prime := fun _ => True` from a module other than
  `X`, refused for its module part; the same from module `X`, refused because its display name
  `Nat.Prime` is the library's; a new public `Nat.foo` where the library has
  `_private.M.0.Nat.foo`, refused because the display names are the same; a private helper of the
  submission's own module with a fresh name, which passes; a private constant that is the same
  declaration as the library private constant it prints as, which passes, and the same with
  another kind, or mentioning a name that another module of the image declares otherwise, both
  refused.
- **A smuggled axiom** (steps 3 and 5): a new `axiom`; an axiom named `propext` in another namespace
  (`n05_axiom_named_propext`); a `quot` line; a library theorem that rests on `sorryAx`, used as a
  lemma; a statement entry used as a lemma; an entry whose stored export no longer hashes to its
  `entry_sha256`, which is refused.
- **`native_decide`** (step 3): `Lean.ofReduceBool`, `Lean.ofReduceNat`, and from v4.36 the axiom it
  declares; a reference to `Lean.reduceBool` or `Lean.reduceNat` without either axiom.
- **A statement mismatch** (step 3): a weaker statement; universe parameters used the other way
  round (`n22_universe_swapped`) and at one universe (`n23_universe_diagonal`); a disproof of a
  target stated as a proof; a solution written with `type_of%` and renamed universes, which passes
  (ADR 0049).
- **Reuse** (step 6): an export that passed naming `X`, sent again naming `Y`, which #325 does not
  answer; the same export in a new namespace, which #325 does not answer and a known-declarations
  run answers, binding the names there and naming the reused kernel results in its attestation; a
  public request whose declarations are known only as private entries, which runs its kernels;
  `fresh: true`, which runs.
- **A kernel change** (step 8): a successor S whose new kernel passed its gate, with no hold for a
  library replay; an entry of E imported in S before S's re-check, which counts and is not held; a
  strengthen re-check in S that rejects an entry, which takes it back with every entry that rests
  on it, after which a submission that imports either is refused with `entry_not_counted`; a
  `may_accept` record against a binary that accepted an entry, under which a submission that
  imports it is refused with `entry_not_counted` and its re-check's place in the queue; a
  `may_accept` record against a counted kernel of S itself, with no fix yet, under which S refuses
  this kind with `environment_defect`, and a submission that names E is refused the same way; a
  successor whose image declares an entry's name.
- **A library constant whose value changed** (steps 5 and 8): in E, whose image has
  `def Lib.c : Nat := 1`, an entry `X : Lib.c = 1 := rfl`; then a successor S, from a library
  release, whose image has `Lib.c := 2` with the same type. X is `entry_not_counted` in S because
  `Lib.c` has another `closure_sha256` there. A submission in S that imports X and proves `False`
  with `by decide : Lib.c ≠ 1` is refused at intake, and S's re-check of X fails. The same with
  `h : Foo.c = 3 := rfl` in E and `Foo.c := 4` in S, where S's image comes from a `may_reject` fix
  of E's image.
- **A cascade** (steps 5 and 8): a public pair Y made in S that imported an entry X of E; then a
  `may_accept` record that names only E's binary. Y's run and listing are taken back with X, and Y
  leaves search until X counts again.
- **Limits per account** (step 6): a fifth check in flight at a cap of 4, which is `queued` and
  starts when one ends, and one whose wait passes 60 s, which ends with `in_flight_cap`; a `decide`
  proof past 30 s without the opt-in, in the lane, as a batch item, and after a memory fault in the
  lane, each a fault with `kernel_time_limit` at 30 s; with the opt-in and less than an hour of
  budget, refused with the date it renews; with the opt-in and budget left, a retry on the batch
  path that faults at the step limit and is charged its kernel-seconds past 30 s; several opt-in
  batch items started at once against a budget that holds the reservation of one, of which only
  one starts; an importer of an entry made past 30 s whose kernels reach 30 s, which faults and
  names the entry; an advisory kernel past 30 s, a fault of that kernel only.
- **The path off** (steps 6 and 7): with `QED_EXPORT_CHECKS` not naming the environment, a
  submission of this kind is refused with `export_checks_off`, and no run or entry is made. A
  compile run makes no entries in any environment.
- **A malformed or huge export** (steps 3 and 5): a forward reference; a name declared twice
  (`n19_name_twice` in text); a line over 1 MiB; a file over 16 MiB; 20,001 declarations; an
  expression nested past the reader's bounds; a term whose unshared size is exponential; an unknown
  format or Lean commit in the header; an export whose canonical form differs from its bytes, read
  by the kernels in the canonical form; a submission that carries an `.olean`; a chain of private
  registry modules, each within the limits, whose closure is over 16 MiB together, refused at intake
  with the closure's size before any slot is leased.
- **A reference to someone else's private entry** (steps 5 and 7): by module hash and by name in
  their namespace, each with the same response, statements and timing as a hash that does not exist.
- **Others** (steps 3 to 6): an `unsafe` definition and a `partial def`; a library constant or an
  entry typed differently on the client (refused as an environment mismatch, naming it); an
  inductive type whose recursor proves `False` under lean4lean `61ff34d` (lean4lean `ba5cc53`'s
  case), rejected by both counted kernels; an imported entry made in E, whose kernel binary S's
  profile no longer names, which counts in S and is imported there (decision 13); an imported copy
  entry of a library theorem, which is not refused.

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
- **Count an entry in a successor only after the successor's re-check, and keep the old
  environment serving until then.** This was round 1's answer. At 100x one changed kernel needs
  about 36,000 core-hours of re-checks per month of entries (decision 13), so the old environment
  and its pools could serve for months, and a submission that imports entries of both could have no
  environment. Rejected for decision 13: the owner chose the first option of question 5.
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
- The change to each advisory kernel that option (d) of decision 10 needs, each through ADR 0052
  decision 3's gate. No step of Work makes it yet.
- ADR 0046's pair groups on the batch path: several members' kernel steps in one batch pod, for one
  account's private items.
- Storage of entries and of their exports, from Work 1's sizes.
- Whether a namespace can be handed to another account. A binding is never changed.
- Entries are per environment. A successor environment carries them under decision 6's rule, with
  re-checks as evidence (decision 13). Another toolchain has its own.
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

Each step is one pull request. Steps 2 to 12 wait for the owner's acceptance of ADR 0058. This
record is accepted, and AGENTS.md carries the amended principle 1 ("For the owner", 1). Steps 2 to
8, 10 and 12 touch the trust boundary and need the second reviewer. Every step ships behind
`QED_EXPORT_CHECKS`, which names no environment until step 10 (decision 1). Each step measures what
its own code makes measurable, and step 10 sets decision 1's limits and decision 10's figures from
those measurements.

1. Measure now, with ADR 0055 Work 3, what exists: the delta exports of 1,000 cohort pairs, made
   with the delta exporter ADR 0055 measured (bytes, lines, new declarations, external constants);
   the distinct import sets of the 66,260 pairs and of their challenge modules, which decide the
   pools of decision 5 and the closure exports of step 12; how many challenge modules a live Left to
   Solve pull request brings (decision 10); how many cohort pairs need more than 30 s of CPU in a
   counted kernel, from the cohort runs' kernel steps (decision 4, owner question 6); refill CPU
   under runsc and runc on a Lean node (decision 8). It sets the first limits of decision 1.
2. `qed-export --delta` for v4.33.1 with the import header, the external constants and their types,
   and the second-line check; the library name table, keyed on the image's digest alone, with each
   constant's type hash and binder kinds and each theorem's value hash (ADR 0055, Work 5).
3. The reader's delta mode: external references, the canonical form `qed.canonical-export/v1` with
   its sharing rule, the limits, name resolution with the private-name rules, axioms and statement
   pinning, in the analysis child of #318; the printer's rules for constants outside the library
   image and for binder kinds from the name table and stored entries (decision 3); the reader's time
   and peak memory on step 1's exports; the attack corpus classes that name this step.
4. The export input of `qed-leanchecker` and `qed-lean4lean` under rules 1 to 4 of decision 5, in
   slot mode and as a one-shot step command, with parsers that share no code; the slot request's
   digests and registry module imports; each kernel's parser in the environment file and in
   `listing::enough`; `same-verdicts.sh` in export mode; the differential fuzzing; slot kernel
   memory as decision 10 says.
5. Registry entries and modules: the migration, `qed.entry/v1`, `qed.registry-module/v1` with its
   environment, Lean module name, imports and sizes, namespaces, the two scopes, statement entries,
   the closure limit at intake, the counting rule of decision 6, and the record of trusted checks
   per verifier.
6. The run kind on ADR 0055's lane and slots (its Work 1 and 4) and on the batch path (decision 12):
   the 30 s kernel limit on every run, advisory steps included, the opt-in and its budget with the
   reservation at each start, the `queued` state and its deadline, the defect gate of decision 5,
   the `library` attestation field and the other attestation fields; the counted result with its
   journal, which waits for ADR 0053 to cover tier runs and for ADR 0055 Work 6's journal, the
   answer waiting for the seal until then; #325's key for this kind; known-declarations runs; the
   cap per account; the p95 time of a check and `finalizeImport` in a generic slot, measured.
7. Intake surfaces: REST and batch items, MCP, `qed push --check` with `qed-export` in the CLI
   archives; the OpenAPI document, `connect.md`, `skill/qed/SKILL.md`, and the trust boundary in
   `docs/verification.md`.
8. Entries across a kernel change, with ADR 0052 Work 4 to 8: the strengthen pass over registry
   modules, `relist` and `entry_not_counted` under `may_accept`, the cascade to every entry and run
   whose closure held an entry that stops counting, the `closure_sha256` check and decision 2's
   rules where a link changes the image, with the re-check that follows, and the routing of
   decision 13.
9. Listings as decision 7 decides: the source as submitted, a page that never says QED compiled
   it, and public entries that any account can import at once.
10. The Qualification gate on 1,000 cohort pairs and the whole attack corpus, and the bars of
    decision 10: p50 to the counted result at most 0.97 s and CPU per check at most 8 s, on cpx52.
    Only when the gate and both bars pass does `QED_EXPORT_CHECKS` name `v4.33.1-fc-9097e2f9`; a
    miss keeps it off. The owner chose option (a) of decision 10, so this step waits for step 12.
11. After step 10, the backfill of decision 9: the 66,260 pairs and their challenge modules as
    submissions of this kind, within the owner's 3 hours if decision 10's figures hold. Their
    exports may come from a compile outside QED's verification service. The compile path is not
    changed.
12. Library closure exports per import set, for option (a) of decision 10: made once per import set
    in a sandboxed step, stored by SHA-256, and named in each attestation that used one. For the
    measured pair's set one is about 34 MB and 4.9 s of CPU on the runners (ADR 0055); step 1's
    count of import sets gives the storage and CPU in all.
