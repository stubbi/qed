# 0056: Check submitted declarations against the registry

Status: proposed, 19 Dec 2026. Touches verdict soundness and the trust boundary (decisions 1 to 8):
the owner (stubbi) reviews it, and so does a second reviewer: "A change that touches the boundary
gets a second reviewer" (AGENTS.md:110). Builds on ADR 0055 (decisions 2 to 7 and its Work list),
ADR 0048 (a sealed set means every module of the library image passed every counted kernel), ADR
0052 (counted kernels per Lean version, their gate and re-checks), ADR 0025 (decision 3, reuse and
privacy; decision 4, what a warm path keeps), ADR 0026 (an environment per module's own closure),
ADR 0023 (module records), ADR 0046 (pair groups), stubbi/qed#314 (a name a module shares with its
imports) and stubbi/qed#325 (identical inputs, open). Amends ADR 0055's Work list and the part of
its decision 2 that makes warm build sandboxes (decision 11), and ADR 0055 decision 6's verdict rule
for runs of the kind added here (decision 5). Option B of decision 7 would amend AGENTS.md principle
1; the owner decides. ADR 0053 is reserved by stubbi/qed#320 and keeps its number.

## Context

**The goal.** The owner set it on 19 Dec 2026. QED must become the backend of Left to Solve
(lefttosolve.com). It must verify everything Left to Solve verified before: a cohort of 66,260
Formal Conjectures pairs in environment `v4.33.1-fc-9097e2f9`. It must then handle Left to Solve's
traffic "and even much faster than that (say 100x)", while staying "independent and bigger than
that".

**The direction.** The owner's words, 19 Dec 2026: "we don't need compilation but only verification
and once verified can add it to our registry again and use the registry as lookup for future
verifications as well".

**What a check costs today.** Measured on 19 Dec 2026 (ADR 0055, Context and decision 8):

| What | Measured |
| --- | --- |
| A Formal Conjectures pair: Lean's elaboration of the proof | about 1.1 s |
| The same pair: each counted kernel's check of the run's new declarations | 0.02 to 0.2 s |
| Imports of the library per pair, across its steps | 6 to 8 |
| A counted kernel step of that pair, CPU on the runners, import included | 2.1 s each |
| A delta export of that pair | about 0.1 s |
| A course file, every step of `qed-verify run` in one container | 0.91 s native (runc), 1.78 s under runsc |
| Production throughput | about 24 pair runs an hour, one run occupying one cpx52 node |
| A repeated draft answered from #325's cache | 3.8 ms at p50 |

**The traffic.** Left to Solve opened 5,729 pull requests on 17 Dec 2026 and 5,769 on 18 Dec, about
240 an hour. 100 times that is about 24,000 an hour, roughly 7 a second. Today's production does 24
pair runs an hour.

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
- `imports`: for each import that is no module of the library image, the registry module it means,
  by hash (decision 6);
- `source`: the Lean source, for display only. No step compiles or reads it;
- for a pair, `target` (a constant of the sealed library, or a statement entry by hash, decision 3)
  and the expected names (`OMA.solution`, then `OMA.disproof`), as a pair spec has them today;
- for a challenge, `statements`: the theorems whose value is `sorry` that become statement entries
  (decision 3);
- `namespace`, where its names bind (decision 6), and visibility, private by default;
- `fresh`, as in #325.

A submission never carries `.olean` files or any other compiled file. A compiled module is a memory
image that Lean's reader maps without validating it (`docs/verification.md`, "What cannot be made
secure here"). QED reads one only from its own sandboxed builds. A submission that carries one is
refused.

The client runs the exporter. On the client, `qed-export --delta` imports the module's environment,
as the client's build did, and writes the declarations the module adds. The `qed` CLI archives carry
`qed-export` for each served toolchain. The exporter is untrusted, as the client is: QED reads its
output as untrusted bytes in every case, as it reads the export of a sandboxed step today.

Initial limits, to be set again from Work 1's measurement of the cohort's delta exports:

| Limit | Value |
| --- | --- |
| Export | 16 MiB, at most 1 MiB a line, at most 20,000 new declarations, at most 256 imports |
| Source | 256 KiB, ADR 0055's cap for a check's source |
| Reader | 5 s of CPU and 2 GiB of address space, in the analysis child of stubbi/qed#318 (open) |
| Counted kernel, check lane | 30 s of CPU, ADR 0055's tier limit (decision 4) |
| Counted kernel, batch lane | the step limit, 1,800 s |
| Requests | ADR 0055's interactive allowance per account; a token is required |

Three surfaces take it, with the same rules and errors that give a code, a message and a next step:

- REST: `POST /api/v1/native/projects/{project}/drafts` with `kind: "export"`, and the same item in
  `POST /api/v1/verification-batches`. Status, events and results are read as today.
- MCP: `push_native_draft` takes the same input, with a description that says when an agent sends an
  export and when a source.
- CLI: `qed push --check FILE.lean` builds the file in the user's Lake project, runs
  `qed-export --delta` there, looks up the registry modules of its imports by name in the
  namespace, and sends export, source, environment and target. It prints the verdict.

A check goes to ADR 0055's interactive lane and streams its answer as server-sent events.

### 2. Name resolution

QED's reader (`crates/qed-verify/src/export.rs`) gains a delta mode, in which an expression may name
a constant the export does not declare. Everything else stays: bounded lines and size, sequential
indices, references only to earlier lines, no name declared twice. The reader then writes the export
back in a canonical form. The kernels receive that form, never the submitted bytes, so that two
readers never read one file two ways. The attestation names both SHA-256s.

Every constant the new declarations refer to resolves to exactly one of:

1. a declaration of the environment's sealed library (ADR 0048), through ADR 0055's library name
   table, within the import closure of the library modules the submission reaches. ADR 0055's rule
   applies as written: a name that several modules of that closure declare resolves only when their
   `closure_sha256` values are identical, and a name the image has only outside the closure does not
   resolve;
2. a declaration of the same submission;
3. an entry of a registry module the submission imports and the submitter may see (decision 6).

A name that resolves to none of these, or to two different declarations, refuses the submission and
names the constant. The reader also compares the type the client's export gives each library
constant with the table's type hash. A difference refuses the submission as an environment mismatch
and names the constant. The kernels never read those types: they use the sealed library's. A refusal
at intake is no verdict. The request ends with a reason and a next step, and no run is recorded. The
refusals of `docs/verification.md`, "Refusals", are another thing: they end a run as a fault.

A submission may only add names. A new name is refused when:

- any module of the sealed library declares it, inside the submission's closure or outside it (ADR
  0055's shadowing case, as in `QedU2 QedL1`);
- an entry of the submission's closure has it;
- the submission's namespace already binds it to another entry.

One clash is allowed, as #314 allows it (`QedModules.toReplay`, `sameTheorem`): a new theorem that
is the same, value included, as a library theorem of its name. Lean realizes equation and congruence
lemmas again in the module that needs them, so an honest export can carry one (ADR 0048, "What the
replay takes as given"). When the submission's closure holds that library theorem, the new one is
left out of the check and resolves to it. Otherwise the new one is checked as the submission's own
and becomes an entry marked as a copy; where a later closure holds both, the name resolves under
ADR 0055's rule for a name that several modules declare. Any other clash refuses the submission.
This goes further than #314, which refuses only names a module's own imports have: an entry
outlives its submission, and later submissions import it beside other modules. Two imported
registry modules that declare one name refuse the submission too, unless the two are such copies.

**The checked environment is built from exactly that closure.** In each kernel process:

1. the library part is `finalizeImport` of exactly the import closure of the library modules the
   submission names and those its registry modules name, directly or through other registry modules,
   listed as a process of its own would list them (ADR 0026, decision 2);
2. then the entries of every registry module in its closure, in import order, added without a check
   (decision 5 says why that is sound). An entry marked as a copy is left out where the environment
   already holds its theorem, as `toReplay` leaves one out;
3. then the submission's own declarations, in the canonical export's order, each through the kernel.

Nothing else enters it. One submission is one unit with one header, as one module is, and its
environment holds its header's closure and nothing more. Two submissions never share an environment:
each kernel process serves one (decision 5). ADR 0026 rejected a union design, in which several
modules, each with its own header, were replayed into one environment that held all their closures,
so that one module's verdict could depend on another module's imports. Here no environment holds a
declaration that the submission's header does not reach, and no name in it binds twice.

### 3. Statement pinning

A pair names its target. The target is one of:

- a constant of the sealed library, such as a Formal Conjectures statement;
- a statement entry the submitter may see. A statement entry is a theorem from a challenge's export
  whose value is `sorry`, such as Left to Solve's `theorem main : … := sorry`, which the challenge
  submission names in `statements`. The kernels check it like any theorem, so its type is a
  well-formed proposition. QED records it as a statement, with its type. It may be a target and is
  never a dependency: a declaration that refers to it rests on `sorryAx` (decision 4).

A library constant that rests on `sorryAx` is likewise a target only. Formal Conjectures states open
problems as theorems proved by `sorry`.

The pair check of `docs/verification.md` applies, with one change: the target's type comes from the
sealed library or from the entry, never from the submission. The solution's first expected name that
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
  `statement_sha256`;
- every constant the statement uses, with where it resolved: a library module, or an entry and its
  namespace, each linked. A definition of the same submission or of an entry is marked as such and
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
- any new `axiom` declaration;
- any `unsafe` or `partial` declaration, the `_unsafe_rec` Lean adds for a `partial def` included.

This is stricter than the listing rule, which lists a result that rests on other axioms as
conditional (`docs/verification.md`, "Listing"). This path gives verified results only. The error
names the declaration and the axiom, and its next step is the compile path for a source that needs
more (decision 9).

**Kernel time.** A proof by `decide` makes the kernel evaluate, and a few lines can keep it busy for
minutes. Lean's kernel bounds nothing when it replays, and QED runs lean4lean with fuel that
outlasts the step limit (ADR 0050). So each counted kernel's process gets 30 s of CPU in the check
lane, enforced from outside its sandbox. A kernel that reaches it is killed, and the check runs once
more in the batch lane at batch priority, where a kernel may take the step limit, 1,800 s. A kernel
that reaches that too ends in a fault: no verdict, never a rejection, never a pass. A kernel that
runs out of its slot's memory is a fault too.

### 5. Kernels

The counted kernels of the environment's profile check the new declarations: the kernels built for
its toolchain (ADR 0052, decision 3). For `v4.33.1-fc-9097e2f9` that is `qed-leanchecker` and
`qed-lean4lean` (`8a3735a`). Each runs in a sandbox of its own, in a pod of its own.

**Prestarted processes, each used once.** This decision takes ADR 0055's slot kernels (decision 2)
and rejects a process that loads entries or library declarations lazily from a store:

- A slot imports the sealed library before its lease, as trusted state (ADR 0055, decision 4). A
  pool for one import set holds `finalizeImport` of exactly that set's closure, made before the
  lease, under ADR 0055 decision 2's pool identity. A submission whose library closure equals the
  set takes a slot from that pool. A generic pool has read every module file of the image
  (`importModulesCore`, files mapped, nothing finalized) and finalizes the submission's exact
  closure after the lease, as ADR 0026's shared import does for each module. How long that takes is
  not measured (Work 1). A submission no pool serves takes a cold slot that imports after the lease:
  about 2 s under gVisor for the measured pair's seven modules, 8.8 s for all of Mathlib (ADR 0055).
- At the lease the worker writes one framed request (ADR 0055, decision 3): the canonical export and
  its SHA-256, the header's library modules, and the canonical export lines of every entry in the
  closure, with their hashes. The slot computes the closure from the header itself. It exits
  non-zero unless that is the closure it finalized and every hash matches, as ADR 0055 decision 5
  step 3's slot checks the headers it receives. It then adds the entries without a check, parses the
  new declarations and adds each through its kernel. It exits 0 only when its kernel accepted every
  new declaration.
- After one request the process exits and the worker deletes the pod (ADR 0055, decision 2).

Each process serves one request because the export reaches code that is not memory safe: Lean's
runtime and its C++ kernel in `qed-leanchecker`, Lean's runtime under lean4lean. An export crafted
to corrupt a process could otherwise decide the next submission's verdict. ADR 0018 forbids a
long-lived Lean process across untrusted submissions.

Lazy loading needs either a long-lived process that serves many submissions or a path from the
sandbox to a store. ADR 0055 decision 2 denies a slot all network traffic. The entries a submission
imports are few and small, so the request carries them.

**Entries enter without a check.** Each imported entry was accepted by every counted kernel, with
the binary the profile names now (decision 6 refuses it otherwise), in its own closure. That closure
is part of this environment, and no name binds twice here (decision 2). Adding constants under new
names does not change whether a declaration type-checks, so the entry's verdict holds here.

**New code.** Both counted kernels of v4.33.1 read compiled modules today. Each gains an export
input in its slot mode (ADR 0055, Work 5): a reader of the canonical export on top of an imported
environment. Before it counts it passes `deploy/lean/replay/same-verdicts.sh` in export mode: every
case of the script at the pinned verifier whose modules can be written as delta exports, the
`QedDup*` fixtures among them, each with the module path's verdict. It also passes the attack corpus
of Qualification. The trusted side reads only each kernel's exit code, so a run's declarations
become entries only when every counted kernel exits 0.

**Independence** (ADR 0055, decision 6). Every counted kernel runs in a sandbox of its own, never
shared with another kernel. The reader is trusted code outside every sandbox. No step runs submitted
code. A run passes when every counted kernel accepts and the trusted analysis of decisions 2 to 4
passes. `check:modules` has no input here, since no compiled module comes from the submitter.
`qed-modcheck` and `qed-export`'s second line make each name of a compiled module bind to one
constant (`n18_constants_swapped`, `n19_name_twice`). In a text export each declaration line names
its constant, the reader refuses a name declared twice, and the kernels read the canonical form the
reader wrote. This amends ADR 0055 decision 6's verdict rule for runs of this kind only.

**Profiles whose counted kernels read only exports.** On `v4.36-six`, nanoda, con-leche and con-ron
cannot import compiled modules. For those profiles trusted code assembles the closure export from
the library's closure export, which QED exports once per import set, and the submission's canonical
delta. Every counted export kernel checks the whole closure, as today (4.2 s each for the measured
pair). A mode that loads a trusted closure without checking it is a change to each kernel, under ADR
0052 decision 3's gate (Left open).

**Advisory kernels and the comparator** run on that assembled closure export, as in ADR 0055
decision 5 step 5. When they run is an owner question (decision 10).

### 6. Registry entries

When every counted kernel of a run exits 0, each of its new declarations becomes an entry. An entry
exists once its run is sealed: nothing is reused from an unsealed run (ADR 0055, decision 7).

- **Key.** `entry_sha256`, the SHA-256 of canonical JSON `qed.entry/v1`: the environment id, the
  declaration's kind, name, universe parameters, type, value (for definitions, theorems and opaques)
  and inductive block, and every constant it refers to as resolved. A library constant enters as its
  module, name and `closure_sha256`, an entry as its `entry_sha256`, a declaration of the same
  submission as its own key. A mutual block is hashed as one, as `closure_sha256` hashes one.
- **Record.** The counted kernels that accepted it (name, binary SHA-256, `qed.kernel-build/v1`
  identity, verdict), the verifier, the sealed replay set and the name table, the run and its
  attestation, its axioms, `closure_sha256` and `statement_sha256`, its owner, visibility and
  namespace.
- **Modules.** A run's entries form a registry module: its imports, its entries in order, and its
  hash (`qed.registry-module/v1`). Later submissions import registry modules by hash. Human names
  are scoped by namespace: a namespace belongs to one account (`lefttosolve/…`). It binds each
  module name once, to one registry module, and each declaration name once, to one entry, for good.
  Every Left to Solve solution declares `OMA.solution`, so a client uses a namespace per unit of
  work, for example one per pull request. `qed push --check` resolves names to hashes at intake. The
  attestation records hashes.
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

**Re-checks** follow ADR 0052. An entry counts while every counted kernel of the environment's
current profile accepted it with the binary the profile names, and no active defect record affects
that binary or the verifier that judged it. When a successor environment changes a counted kernel,
the library is replayed under the new kernels first (ADR 0048). A `recheck` job then runs each entry
through the new kernels in its own closure, in dependency order, from its stored export. That is ADR
0052 decision 7's path 2, kernels only, and here its input is always kept: the export is the entry.
A submission that imports an entry still waiting for its re-check waits for it. A `may_accept`
defect record relists as ADR 0052 decision 6 says. The trusted checks of decisions 2 to 4 run again
over an entry under each verifier release that first uses it, from stored data, in milliseconds, and
are recorded per verifier digest. Only kernel verdicts carry across releases.

**Entries and #325's cache.** #325 answers a whole request whose exact inputs QED verified under the
same worker binary, and it starts empty at every release, about 9 a day. An entry is one
declaration. It outlives releases, since its kernel verdicts are bound to kernel binaries and its
trusted checks run again per verifier, and it is part of later submissions' environments. The two
work together:

- A repeated submission is answered from #325's table, under a key that holds the canonical export's
  SHA-256, the environment, the target, the imported modules and #325's prefix: 3.8 ms at p50.
- A submission whose new declarations all are entries in the submitter's scope already, with the
  same names in the same namespace, adds nothing. After a release it is answered from those entries
  without a kernel: its trusted checks run, and its kernel verdicts are the entries'. The answer
  names the runs behind them as `reused_from`.

Every check that passes on the compile path (decision 9) registers its checked declarations as
entries too, from its own export.

### 7. Source and listings (owner question)

The verdict is about the term. A listing can treat the source in one of three ways:

- **A. QED compiles the source before listing.** A compile run follows the check in batch room. The
  listing waits until its export gives the same entries. Each listed result then costs a compile, at
  the compile path's cost and pace (ADR 0055: about 1.25 s of elaboration and 2.4 s of import under
  gVisor for the measured pair, more in batch).
- **B. The source is shown as the author's, with a mark of its own.** The page says that QED checked
  the term the author's export holds and did not compile this text. The statement on the page is the
  one QED prints from the export, as today. A compile in spare room can later add that QED compiled
  the source to the same term.
- **C. No source is shown.** The page shows the term only.

Recommendation: B. Principle 2 already makes the Lean statement the claim, and the page already
shows the statement QED printed. B needs principle 1 of AGENTS.md amended: "a sandboxed build, an
export of the compiled environment" becomes "a sandboxed build and an export of the compiled
environment, or an export the submitter sent, checked against the sealed library and the registry".
The owner decides.

### 8. Sandbox (owner question, with the second reviewer)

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
  per node, as ADR 0046 runs a pair group's members. It makes no pod per check. ADR 0046 allowed it
  only for one account's private items.

What runsc costs here: a counted kernel's import took 1.93 s under runsc against 0.77 s under runc
for the measured pair's modules, and `import Mathlib` 8.84 s against 3.55 s (ADR 0055, wall times on
the runners). The check of the new declarations is 0.02 to 0.2 s either way. A slot imports before
its lease, so runsc costs refill CPU, which is capacity, and adds little to the answer's time.

Recommendation: (a) for the first release. Work 1 measures the refill CPU on a Lean node. If it
binds (decision 10), (b) or (c) gets an ADR of its own with the second reviewer. The owner decides.

### 9. Where compiling stays

- **The /learn course.** People type source in the browser. ADR 0055's warm build sandboxes and its
  steps for a course file stay.
- **Source-only backfills, once.** Left to Solve's 66,260 pairs exist as source. QED compiles each
  once in batch, in ADR 0046's pair groups (one account's private items), exports the delta in the
  sandbox, and checks it on this path. The cohort has 61,844 distinct challenge module keys (ADR
  0046). Each becomes a registry module once, with its statement entries, and the solutions' checked
  declarations become entries. After the backfill, Left to Solve sends exports.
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

ADR 0055's compile path costs 16 s on its counted path for the same pair, and production today
spends a node for each of about 24 pair runs an hour.

- **24,000 checks an hour** at 8 s need 192,000 core-seconds an hour, about 53 cores busy. A cpx52
  has about 11.25 allocatable vCPU, so that is about 5 nodes at full use and 8 at 60%, within the
  authorised 16.
- **A challenge that imports all of Mathlib** costs 8.6 s of CPU per import on the runners (ADR
  0055), about 31 s per check on cpx52. 24,000 an hour then need about 207 cores, more than the 180
  allocatable on 16 nodes. Refill imports bind. What lifts them: a lighter sandbox (decision 8; the
  import's wall time is about 2.5 times shorter under runc), a fork per check from a process that
  imported once (ADR 0055's zygote, Alternatives), or restore (0.67 s against 2.35 s for the pair's
  imports, ADR 0055 decision 4).
- **Slot pods.** Two per check, 13.3 a second at 24,000 an hour. A slot lives for its pod's start (4
  to 7 s, ADR 0024), its import (2 to 9 s), its check and its deletion, about 7 to 17 s, so about
  100 to 230 slot pods exist at once, plus the ready margin. The `qed-verify` quota's 50 pods, about
  18 of them for sandboxes, must grow (ADR 0055, decision 8). The rate at which nodes make and
  delete pods is not measured.
- **Metric series.** 13.3 pods a second at 8 series a pod make about 9.2 million new series a day.
  ADR 0055 decision 8 found 5.5 million a day fills the store's volume in about 8 days. Per-pod
  series of slot pods must be dropped, as ADR 0055 decision 8 says.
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

**Advisory kernels (owner question).** The five v4.36 export kernels cost about 21 s of CPU per pair
on the runners (ADR 0055: 4.2 s each), about 37 s on cpx52. That is about 2.5 cores at today's 240
checks an hour and about 250 cores at 24,000, more than the pool. The comparator is not measured.
The requester's answer comes from the counted kernels in every option (ADR 0055, decision 5, step
5). The options:

- (a) every check gets the advisory kernels before its seal and listing, as ADR 0055 has it.
  AGENTS.md principle 1 stays as written. Near 24,000 an hour seals and listings fall behind;
- (b) the seal and the listing rest on the counted kernels, and the advisory kernels run afterwards
  in spare room, each result a run of its own that names the first, as ADR 0052 decision 8's
  strengthen pass does. Principle 1's "a replay through every kernel QED runs" would then mean the
  counted kernels;
- (c) the advisory kernels on a sample.

Recommendation: (a) now, since today's traffic needs about 2.5 cores for them. ADR 0046 recorded
that the owner did not approve counted kernels alone for the cohort, and (a) changes nothing there.
Revisit (b) when the oldest run with a counted result and no seal is more than an hour old.

**Targets.** For a check in the lane with a ready slot, provisional until Work 1:

| Phase | Basis | p50 |
| --- | --- | ---: |
| API, limits, staging | estimate | 10 ms |
| Reader, resolution, axioms, pinning | not measured | 50 ms |
| Lease, request written to both slots | ADR 0055 | 30 ms |
| Both kernels, export parse and check, at once | 0.02 to 0.2 s measured beyond import | 0.3 s |
| Exits seen by the worker | with `EventedPLEG`, ADR 0055 | 150 ms |
| Record and answer | ADR 0055 | 20 ms |
| **Total** | | **about 0.56 s** |

A repeat answered from #325's table takes 3.8 ms at p50. Elaboration moves to the client, where Left
to Solve's CI runs it now.

### 11. What changes in ADR 0055's Work list

| ADR 0055 Work | After this decision |
| --- | --- |
| 1. The interactive lane | Stays. Declaration submissions use it. |
| 2. Reuse of sealed results (#325) | Stays. It answers repeated declaration submissions; entries add reuse per declaration (decision 6). |
| 3. Measure on one Lean node | Stays, with Work 1 here. |
| 4. `qed-verify slot`, the allocator, the attach channel | Stays. Kernel slots use them. |
| 5. Slot modes of the counted kernels, the delta export, the name table | Stays. The slot modes gain an export input (decision 5). The delta export also ships to clients in the CLI. The name table gains each constant's type hash and binder kinds. |
| 6. Images and pools per hot public challenge; the counted result | The counted result stays. Images and build pools per challenge are needed only for /learn and source-only clients. Statement entries take a challenge's place on this path. |

Warm build sandboxes (ADR 0055 decision 2, and decision 5 steps 1 and 2 for a pair) are needed only
for /learn and for clients that send only source.

## What the trust model keeps

- Every verdict comes from QED's counted kernels, each in a sandbox of its own, used once. The
  client's compiler, exporter and kernels decide nothing.
- The trusted side reads exports, exit codes and hashes it computed (ADR 0003, decision 1). The
  export now comes from the submitter. Its bytes were untrusted before too.
- Library declarations rest on the sealed replay of their image (ADR 0048). An entry rests on the
  counted kernel binaries that accepted it, and on re-checks when they change (ADR 0052).
- A private input answers its owner only, and no public result rests on it (ADR 0025, decision 3).

## Qualification

ADR 0018's qualification applies, as in ADR 0055. The gate: on 1,000 pairs drawn from the cohort and
on the corpus's good pairs, this path passes exactly what the compile path passes, and every fail of
the compile path is a fail or a refusal here. The attack corpus gains these cases, each through this
path, each named with the result it expects:

- **Shadowing a library name:** an export that declares `Nat.add`; one that declares a name a
  library module outside its closure declares (the shape of `QedU2 QedL1`); one that declares a name
  an imported entry has; two imported registry modules that declare one name; a theorem the same as
  the library's of its name, value included, inside the closure (left out, the shape of `QedDupI`)
  and outside it (checked, an entry marked as a copy); and one with another proof (`QedDupT`), which
  is refused.
- **A redefined definition used in the statement:** a pair whose solution states its theorem about
  its own `Prime` (a fail: the types differ); an export that declares the target's definition again
  (refused); a free-standing theorem about its own definition, which passes and whose page marks the
  definition as the submission's.
- **A smuggled axiom:** a new `axiom`; an axiom named `propext` in another namespace
  (`n05_axiom_named_propext`); a library theorem that rests on `sorryAx`, used as a lemma; a
  statement entry used as a lemma; an entry whose stored export no longer hashes to its
  `entry_sha256`, which is refused.
- **`native_decide`:** `Lean.ofReduceBool`, `Lean.ofReduceNat`, and from v4.36 the axiom it
  declares.
- **A statement mismatch:** a weaker statement; universe parameters used the other way round
  (`n22_universe_swapped`) and at one universe (`n23_universe_diagonal`); a disproof of a target
  stated as a proof; a solution written with `type_of%` and renamed universes, which passes (ADR
  0049).
- **A malformed or huge export:** a forward reference; a name declared twice (`n19_name_twice` in
  text); a line over 1 MiB; a file over 16 MiB; 20,001 declarations; an expression nested past the
  reader's bounds; a term whose unshared size is exponential; an unknown format or Lean commit in
  the header; an export whose canonical form differs from its bytes, read by the kernels in the
  canonical form; a `decide` proof that keeps a kernel past 30 s, then past the step limit, which
  faults; a submission that carries an `.olean`.
- **A reference to someone else's private entry:** by module hash and by name in their namespace,
  each with the same response, statements and timing as a hash that does not exist.
- **Others:** an `unsafe` definition and a `partial def`; a library constant typed differently on
  the client (refused as an environment mismatch, naming it); an inductive type whose recursor
  proves `False` under lean4lean `61ff34d` (lean4lean `ba5cc53`'s case), rejected by both counted
  kernels; an imported entry whose kernel binary the profile no longer names, which waits for its
  re-check.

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
- Storage of entries and of their exports, from Work 1's sizes.
- Whether a namespace can be handed to another account. A binding is never changed.
- Entries are per environment. A successor environment carries them by re-check (decision 6).
  Another toolchain has its own.
- Whether each public entry gets a page of its own, indexable once verified.
- Whether the interactive allowance is paid (as ADR 0055 left it).
- Registry search in place of tactic automation. The owner asked on 19 Dec 2026 whether agents could
  use QED's registry search to find the theorems a proof cites, instead of compiling with tactic
  automation. The kernel needs every implicit argument, instance and universe level spelled out, so
  some step still has to fill those in. When a proof names its lemmas explicitly, found through
  registry search instead of `simp` or `exact?`, that step could be light: it needs only the cited
  theorems' types and the relevant instances, fetched from the registry, with no full Mathlib
  loaded. Lean does not offer that today. It is research and engineering of its own, outside this
  ADR. Search quality therefore matters for agents: on MathlibQR's 388 queries whose answer QED
  lists, the right statement in the top 10 rose from 12.4% to 33.2% with #317's ranking by
  statement constants (`docs/research/search-evaluation.md`).
- Registry search can stand in for the lemma search that `exact?`, `apply?`, `rw?` and `simp`
  without a lemma list run inside a compile. ADR 0057 (proposed) decides how: the agent asks QED
  for the verified lemmas that fit its goal and for the imports they need, names those lemmas in its
  proof, compiles with the environment's Lean release, and sends the export to this path, which
  checks it as it checks any other. A light compile step that fetches only the cited theorems and
  their instances from the registry stays open in ADR 0057 (decision 8). Lean loads an environment
  by whole modules, and instance search needs every instance in scope, so that step would need
  changes to how Lean loads an environment.

## Work

Each step is one pull request. Steps 2 to 6 wait for the owner's acceptance of this record. Steps 2,
3, 4, 5 and 6 touch the trust boundary and need the second reviewer.

1. Measure, with ADR 0055 Work 3: delta exports of 1,000 cohort pairs (bytes, lines, new
   declarations, external constants); the reader's time and peak memory on them; slot kernel memory
   as decision 10 says; `finalizeImport` after the lease in a generic slot; refill CPU under runsc
   and runc. It sets the limits of decision 1 and the figures of decision 10.
2. `qed-export --delta` for v4.33.1 with the import header, the external constants and their types,
   and the second-line check; the library name table with each constant's type hash and binder kinds
   (ADR 0055, Work 5).
3. The reader's delta mode: external references, the canonical form, the limits, name resolution,
   axioms and statement pinning, in the analysis child of #318; the attack corpus of Qualification.
4. The export input of `qed-leanchecker` and `qed-lean4lean` in slot mode, with `same-verdicts.sh`
   in export mode.
5. Registry entries and modules: the migration, `qed.entry/v1`, `qed.registry-module/v1`,
   namespaces, the two scopes, statement entries, and the record of trusted checks per verifier.
6. The run kind on ADR 0055's lane and slots (its Work 1 and 4): attestation fields, the counted
   result, and #325's key for declaration submissions.
7. Intake surfaces: REST and batch items, MCP, `qed push --check` with `qed-export` in the CLI
   archives; the OpenAPI document, `connect.md`, `skill/qed/SKILL.md`, and the trust boundary in
   `docs/verification.md`.
8. Listings as the owner answers decision 7, with the amendment of AGENTS.md principle 1 if B.
9. The Qualification gate on 1,000 cohort pairs, then the backfill of the 66,260 pairs (decision 9).
10. Re-checks of entries when kernels change, with ADR 0052 Work 4 to 8.
