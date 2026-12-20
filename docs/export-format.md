# Export formats for checks of submitted declarations

The formats of ADR 0056 (`docs/decisions/0056-check-submitted-declarations.md`): what a client
sends, what trusted code builds once per library image, and what QED's reader hands the kernels.
QED verifies; it does not compile. A client builds its module, runs `qed-export --delta` and sends
the result. QED reads it as untrusted bytes, resolves every name against what it trusts, and has
its counted kernels check the declarations.

Everything here is off until an environment is named in `QED_EXPORT_CHECKS` (ADR 0056, decision
1). It names none by default, and with it empty every path QED has today is unchanged.

| Format | Written by | Read by |
| --- | --- | --- |
| `qed.delta-export/v1` | `qed-export --delta` on the client (untrusted) | the reader (`crates/qed-verify/src/export.rs`, delta mode) |
| `qed.library-name-table/v1` | `qed-verify name-table`, from `qed-export --library` of the pinned image, in a trusted step | the reader |
| `qed.canonical-export/v1` | the reader | the counted kernels' export input (ADR 0056, decision 5) and the registry (decision 6) |
| `qed.delta-reading/v1` | the reader, in the analysis child | the worker |

## The delta export, `qed.delta-export/v1`

`qed-export --delta MODULE` imports `MODULE` with its imports, as the client's build did, and
writes the declarations the module adds (`deploy/lean/qed-export/QedDelta.lean`). It is built for
Lean v4.33.1; the qed-export of v4.36 and later exits 2 on `--delta`.

It is Lean's NDJSON export format 3.1.0 (lean4export at v4.33.0), one JSON object a line, with
these differences.

Each submission must have at least one declaration left after removing compiler-only definitions
and copies already in scope. An empty submission is refused with `export_malformed` before either
counted kernel starts.

**Line 1** names the module and its direct imports:

```json
{"meta":{"exporter":{"name":"qed-export","version":"qed.delta-export/v1"},"format":{"version":"3.1.0"},"lean":{"githash":"…","version":"4.33.1"},"qed":{"delta":"qed.delta-export/v1","imports":[["Mathlib","Data","Nat","Prime","Basic"]],"module":["Submission"]}}}
```

Names in the `qed` object are arrays of their parts: strings, and numbers for numeric parts. QED
spells a name by joining its parts with `.` and quoting a part that is not a plain identifier with
`«»` (`plain_name` in `export.rs`). A name part that contains `«` or `»` is refused, because two
names could then be spelled alike.

**Name, level and expression lines** are those of format 3.1.0: `{"in":i,"str":{"pre":p,"str":s}}`,
`{"in":i,"num":{"i":k,"pre":p}}`, `{"il":i,"succ":l}` and so on. Name 0 is the anonymous name and
level 0 is `zero`; neither has a line. Every index is the next one of its kind, and every reference
is to an earlier line. Two differences from lean4export:

- an expression is written once and shared only where it recurs as Lean's `Expr.equal` sees it:
  the same term with the same binder names and binder kinds. lean4export shares up to `Expr.eqv`,
  which ignores both, so the binder kinds it writes for a term can be another term's;
- there are no `mdata` lines (metadata is left out, as lean4export leaves it out by default), and
  every `letE` has `"nondep":false`. The reader refuses an `mdata` line in a delta export.

**Declaration lines** are those of format 3.1.0: `def`, `thm`, `opaque` and `inductive` (with its
`types`, `ctors` and `recs`), and `axiom` and `quot`, which the reader refuses in a submission
(ADR 0056, decision 4). The module's own declarations are all there, private and auxiliary ones
included: every constant of the module's compiled data. Each comes after everything it mentions,
except members of its own inductive block, and except `partial` and `unsafe` definitions that
mention each other.

An `inductive` line holds the block's types in the order of `all`, their constructors type by type,
and the module's recursors for them in the order of Lean's `Name.quickCmp` (by the name's hash,
then by the name), which is the order lean4export writes them in: it keeps them in a `NameSet`.
The reader's closure hash of a block depends on the order of its members, so the delta export and
the whole export must agree on it. For `Lean.Syntax` that order is `rec_2`, `rec`, `rec_1`.

The reader takes a block of a delta export only in that order, so that a block has one closure
hash and one canonical form. It refuses the export (`export_malformed`) unless:

- the types are those the first type's `all` lists, in that order, and every type lists the same
  `all`;
- the constructors are those the types list in their `ctors`, type by type and in that order, and
  each names as its type the type that lists it;
- the recursors are in the order of `Name.quickCmp`: by Lean's `Name.hash` (`Name.anonymous` is
  1723, a string part mixes in the MurmurHash64A of its UTF-8 bytes with seed 11, a numeric part
  its value; `Lean.Name.hash` in Lean's `Init/Prelude.lean`), then part by part from the last.

**`extern` lines** stand for constants outside the module:

```json
{"extern":{"levelParams":[12],"name":40,"type":311}}
```

There is one for every constant a declaration of the module mentions, in a `const` expression or
as the structure of a `proj`, that the module does not declare. It comes before the first
declaration that mentions the constant. It gives the constant's name, universe parameters and type
as the client's environment has them. QED never checks a declaration against these types: it
compares each with what it trusts for that name (the name table, or a registry entry) and refuses
the submission when they differ (an environment mismatch). The kernels use the library's and the
entries' own declarations.

**The second line.** Before it writes anything, the exporter checks that the module's data is one
to one, as qed-export checks every module it exports: as many names as constants, the i-th constant
under the i-th name, no name twice. Otherwise it exits 1. This is a second line behind QED's module
check, which refuses such modules first.

### The library stream

`qed-export --library ROOT...` imports the given modules and writes the delta export of every
module of their import closure, one after another, each after its imports, in the order Lean read
them (`env.header.moduleNames`). Each module's export starts with its own line 1 and has its own
indices. QED's name table builder reads that stream.

## The library name table, `qed.library-name-table/v1`

What QED trusts about each constant of a pinned library image. Trusted code builds it once per
image, from `qed-export --library` of the image's root modules, with `qed-verify name-table`. It is
keyed on the image's digest alone (ADR 0056, decision 2). It is stored and named by its SHA-256;
every attestation of a check of this kind names that SHA-256, and a slot request carries it.

The builder reads each module's export in turn and parses it with QED's reader. It resolves each
`extern` line within that module's import closure, in the modules it has already read, under ADR
0055's rule: a name that several modules of the closure declare resolves only when their
`closure_sha256` values are identical, and a name declared only outside the closure does not
resolve. The builder stops at the first module that breaks a rule. It also stops when an `extern`
line's type differs from the type the declaring module gave, or when two different names are
spelled alike.

The file is NDJSON. Line 1 is the header:

```json
{"constants":C,"display":D,"environment":"v4.33.1-fc-9097e2f9","exporter":"qed.delta-export/v1","format":"qed.library-name-table/v1","image":"ghcr.io/stubbi/qed-env@sha256:…","lean":{"githash":"…","version":"4.33.1"},"modules":M,"sections":{"constants":bytes,"display":bytes,"index":bytes,"modules":bytes},"stride":32}
```

Four sections follow, each the given number of bytes: modules, constants, display names and the
index. A reader holds the modules and the index, and reads only the few lines a lookup needs.

**Modules**, M lines, in the order of the stream (every module after its imports):

```json
{"imports":[0,3,17],"module":"Mathlib.Data.Nat.Prime.Basic"}
```

`imports` are the line numbers, from 0, of the module's direct imports in this section.

**Constants**, C lines, sorted by name, byte by byte:

```json
{"decls":[{"axioms":["propext"],"binders":"113","closure":"…","kind":"theorem","levelParams":["u"],"module":812,"statement":"…","type":"…","value":"…"}],"name":"Nat.Prime.two_le"}
```

One element of `decls` for each module that declares the name, by module line number. A name is
declared by more than one module where Lean realizes the same theorem again in another module.

| Field | What |
| --- | --- |
| `kind` | `axiom`, `def`, `theorem`, `opaque`, `quot`, `inductive`, `constructor` or `recursor` |
| `levelParams` | the universe parameter names, in order |
| `type` | `type_sha256`: the type's structure, binder names and kinds left out |
| `closure` | `closure_sha256` (`docs/verification.md`, "Hashes") |
| `statement` | `statement_sha256` |
| `value` | for a definition, theorem or opaque: the hash of its value, as `type` hashes a type. It decides whether a new theorem is the same as a library theorem of its name, and whether a new private constant is the same as the library constants whose display name it has (ADR 0056, decision 2) |
| `binders` | the binder kinds of the type's leading `∀`s, one digit each: `0` default, `1` implicit, `2` strict implicit, `3` instance implicit. The printer hides arguments by these (decision 3) |
| `axioms` | the axioms the constant rests on, sorted |
| `native` | `true` when the constant's closure mentions `Lean.reduceBool` or `Lean.reduceNat`, which a kernel evaluates with compiled code; left out when `false`. The reader refuses a submission that mentions such a constant (`native_decide`) |

All hashes are lowercase hex. They are the hashes `export.rs` computes for a whole export of the
same environment: a constant's `closure_sha256` is the same whether its module was read alone with
its `extern` lines resolved, or in one export with everything it rests on.

**Display names**, D lines, sorted by display name, one for each display name that a private
constant has:

```json
{"display":"Nat.foo","names":["_private.Mathlib.Foo.0.Nat.foo"]}
```

A private name `_private.M.N.rest` displays as `rest` (`display_name` in `pretty.rs`). Together with
the constants section this finds every library constant a page would print under a given name.

**Index**, one line for each `stride`th line of the constants section, from its first line, then
one for each `stride`th line of the display section:

```json
{"at":81920,"key":"Nat.Prime.two_le","section":"constants"}
```

`at` is where that line starts, in bytes from the start of its section, and `key` its `name` or
`display`. A lookup finds the last index line whose key is at most the name it looks for, reads the
lines from there to the next index line in one read, and searches them by key. A reader refuses a
table whose index is not in order, does not start at the first line of each section, or does not
have one line for each `stride` lines.

On a made-up table of the FC image's size (12,000 modules, 1,000,000 constants, 166,667 display
names, 505 MB), with the file in the page cache, opening the table took 6.5 ms and a lookup 6.9 µs
on average and 54 µs at most over 20,000 names, one in ten absent (`cargo test --release -p
qed-verify --lib fc_size -- --ignored --nocapture`, on an Apple M6 laptop). The same table
without the index took 13.1 ms to open and 57.5 µs per lookup, by binary search over the file.

### Build the FC table offline

Use a trusted Linux amd64 host with Python 3.11 or later, cosign, a local Docker daemon and a private
scratch directory on a filesystem that supports hard links. Allow room for the unpacked
library, the probe exports and the table. The compiled parts alone are about 6 GB (ADR 0048).
Before going offline, check both images against their release workflows and cache them **by digest**.

- Use `ghcr.io/stubbi/qed-env@sha256:ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef`
  for `v4.33.1-fc-9097e2f9` (ADR 0058). The script fixes this reference.
- Supply `VERIFY` as the reviewed `ghcr.io/stubbi/qed-verify@sha256:…` reference with
  Lean 4.33.1, the delta exporter and the `name-table`, `delta-check` and `read-delta` commands.
  Set `COMMIT` to the full main commit of that release.

Run from the root of the reviewed checkout. The online step checks the signatures and SPDX
attestations under the main workflows and their exact signing commits, then pulls both images.
For the library, ADR 0033's signing commit differs from the original repack's revision label.
Keep the checkout revision, the verification output and the build output with the candidate.

```sh
python3 scripts/qualification/name-table/build.py prepare "$VERIFY" "$COMMIT"
```

Only after that succeeds, go offline and use the same verifier digest. This step relies on
the trusted local Docker content store. It cannot verify signatures or fetch images.

```sh
python3 scripts/qualification/name-table/build.py build "$VERIFY" candidate
```

The recipe checks the exact `library.json` emitted by the repack, including every dependency
revision and the Lean Git hash. It streams the four core roots and all 10,877 library modules
in a fixed order through `qed-export --library` and `qed-verify name-table`. It checks coverage
and the header, compares a small theorem using `Nat.Prime` with its whole export and requires
the analysis child to read its delta against this table's SHA-256. A conflict importing the full
library, a missing part, a failed probe or a timeout stops the build. Never drop a module to
make the build pass.

The first run produces only a `.candidate`. Review the inputs and the reported identity,
`<environment>:<image-sha256>:<table-sha256>`, with both hashes in lowercase hex. On a clean
builder, repeat `prepare` with the same trusted inputs and go offline. Supply the identity as
`PIN` from the independent review.
The second run rebuilds from the images and refuses any difference in the table hash.

```sh
python3 scripts/qualification/name-table/build.py build "$VERIFY" reproduced --pin "$PIN"
```

The result is `reproduced/v4.33.1-fc-9097e2f9.bin`, still the NDJSON format above. Store it
by its SHA-256. The worker contract is a read-only mount at
`/opt/qed/name-tables/v4.33.1-fc-9097e2f9.bin` with the reviewed triple supplied separately in
`QED_EXPORT_NAME_TABLES`. Never derive the worker pin from the file at startup. This procedure
neither deploys the file nor enables any checks. The probe tests the reader only. Counted
kernel replay and production qualification require their own evidence.

## The canonical form, `qed.canonical-export/v1`

What the reader writes from a submission, and what the kernels read (ADR 0056, decisions 2 and 5).
It holds the submission's own declarations and nothing else: no `extern` lines and none of the
client's types for constants outside it. A constant outside it is named in a `const` expression
and resolves in the kernel's environment, which holds the library image's closure and the entries
of the imported registry modules.

It is format 3.1.0 with one spelling for each value and one order, so that a kernel can write the
same bytes again from the declarations it added (decision 5, rule 1).

**Line 1:**

```json
{"meta":{"exporter":{"name":"qed","version":"qed.canonical-export/v1"},"format":{"version":"3.1.0"},"lean":{"githash":"…","version":"4.33.1"}}}
```

The Lean version and githash are the environment's toolchain's, from QED's environment file, never
the client's.

**Declarations**, in this order: a declaration comes after every declaration of the submission it
mentions; among those that may come next, the one whose name is least, byte by byte, comes first.
An inductive block is one declaration, named by its first type. Only `def` (with `"safety":"safe"`),
`thm`, `opaque` (with `"isUnsafe":false`) and `inductive` blocks with no unsafe member occur.

**Names, levels and expressions** are written when first used, children first. For each declaration
in order, the writer visits its fields in this order and writes what it has not written yet:

- `def`, `thm`, `opaque`: the name, the universe parameter names, the type, the value, the names of
  `all`;
- an inductive block: its types in the order of the first type's `all`, each with its name, its
  universe parameter names, its type, the names of its `all` and of its `ctors`; then its
  constructors, type by type in that order and each type's in the order of its `ctors`, each with
  its name, its universe parameter names, its type and the name of its type; then its recursors in
  name order, each with its name, its universe parameter names, its type, the names of its `all`,
  and for each rule the constructor's name and the right-hand side.

Visiting a name visits its prefix first. Visiting a level visits its parts in order (`max` and
`imax` left then right, a parameter's name). Visiting an expression visits, in order:

| Expression | Parts |
| --- | --- |
| `bvar`, `natVal`, `strVal` | none |
| `sort` | the level |
| `const` | the name, then each universe level |
| `app` | `fn`, then `arg` |
| `lam`, `forallE` | the binder name, the type, the body |
| `letE` | the name, the type, the value, the body |
| `proj` | the structure's name, then the structure value |

Each item gets the next index of its kind when it is written, after its parts. Name 0 (anonymous)
and level 0 (`zero`) are never written. Two expressions are the same item when they are equal as
Lean's `Expr.equal` sees them: the same tree, with the same binder names and binder kinds. There is
no `mdata`, and `letE` has `"nondep":false`.

**Spelling.** Every line is a JSON object written as Lean's `Json.compress` writes it: no spaces,
object keys sorted, numbers in decimal, `natVal` as a decimal string with no leading zeros. In a
string, `"` and `\` are escaped as `\"` and `\\`, newline and carriage return as `\n` and `\r`,
other characters below U+0020 as `\u00xx` with lowercase hex digits, and every other character is
written as itself in UTF-8.

Its SHA-256 is the canonical export's identity: the attestation names it beside the SHA-256 of the
submitted bytes.

**Units.** Each entry the run makes (a declaration, or an inductive block with its constructors and
recursors) is also written alone by the same rules, as a canonical export of its own with the meta
line first: its `lines`, as the registry stores them (ADR 0056, decision 6). A kernel reads the
library imports, then each registry entry's unit, then the submission's canonical export
(decision 5). A unit names the constants it mentions outside itself in `const` expressions, as the
whole canonical export does.

## The reading, `qed.delta-reading/v1`

The reader runs only in the analysis child of stubbi/qed#318
(`crates/qed-verify/src/pipeline/analyze.rs`), one process for each reading. It never runs anything
from the export. For a reading the child gets an address space of 512 MiB (`CHILD_MEMORY_BYTES` in
`delta.rs`, chosen here; a reading of a real module of Init peaked at 46 MiB), 5 s of CPU (ADR 0056,
decision 1), and turns of its own: at most two readings at once in a worker (`CHILD_AT_ONCE`,
chosen here), apart from the turns of a pair's analysis, so that a reading never waits behind a
compile-path analysis. Its answer may take up to 64 MiB. `Analyzer::delta` returns an error under
`QED_ANALYSIS=in-process` rather than read there, where nothing would limit it. The child sets its
limits before it parses the request.

The request (`DeltaRequest`, sent as `Ask::Delta`; `Analyzer::delta` in the worker) names:

- the delta export's path;
- the name table's path and its SHA-256 as the image's record gives it. Before the first reading of
  a table file, `Analyzer::delta` hashes the file and refuses to go on when it differs; it hashes the
  file again when its size or modification time changes;
- the image's digest and the environment the table's header must name, and the environment's Lean
  version and githash;
- which header imports are registry modules (module name to registry module hash), and every
  registry module of the submission's closure with its entries;
- the theorems that are statement entries, and the pair's target if any;
- `namespace`: what the submission's namespace binds, each name to the `entry_sha256` of its entry
  (decision 2);
- where to write the canonical export (`canonical_out`) and the run's entries (`entries_out`).

The reading returns `direct_imports` in header order, including repeated names. The worker needs this order to reconstruct interleaved library and registry imports. The registry closure alone does not distinguish a direct import from a transitive one.

The worker looks the registry modules up before it starts the child. The reader takes them through
the `Registry` trait of `crates/qed-verify/src/delta.rs`, which has one method, `module(hash)`; the
child uses `InMemoryRegistry` over the request's modules, and the registry (ADR 0056, decision 6)
implements the trait over its store, returning only modules the submitter may see. A
`RegistryEntry` holds what the reader resolves, compares and prints with: the name, kind, universe
parameters, type, closure, statement and (for a theorem) value hashes, binder kinds, axioms, whether
it is a copy or a statement entry, and why it does not count, if it does not.

The reader works in this order, and the first rule a submission breaks is the refusal it gets:
the limits on the bytes, lines, names, imports, declarations and depth, and the order of each
inductive block; the header (a module that imports itself, or that has the name of a library
module); the imports (library modules by name, registry modules by the request's map); the registry
closure and its entries; each `extern` line against the library closure and the entries; the new
names; the axioms; the order of the declarations; the canonical export, checked to hold exactly
the declarations the reading lists; each entry's unit and key; the closure's size; the namespace;
the printed statements; the pin.

**Limits**, beyond decision 1's:

| Limit | Value | Refusal |
| --- | --- | --- |
| A name | 4,096 bytes, spelled (`MAX_NAME_BYTES`, chosen here) | `export_too_large` |
| Depth | an expression nested at most 10,000 deep (`MAX_DEPTH`, chosen here): the printer stops at depth 400 and every walk of the reader is iterative, so this only bounds the work of one expression | `export_too_large` |
| References | the walks that find each declaration's references visit at most 4,000,000 expression nodes in all (`MAX_WALK`, chosen here). Declarations that share a large term each walk it, so the work can grow faster than the bytes | `export_too_large` |
| Statements | the printed statements take at most 8 MiB in all (`MAX_STATEMENT_BYTES`, chosen here) | `export_too_large` |
| Entries | the entries' units take at most 64 MiB in all (`MAX_ENTRY_BYTES`, four times the export's cap, chosen here). Each unit writes again the terms it shares with others | `export_too_large` |

On an Apple M6 laptop, in one process with a release build, a made-up export at these limits at once
(16.5 MB, 20,000 declarations, statements of 7.8 MB, entries of 59.6 MB, one expression 9,999 deep)
read in 1.1 s, and one whose entries go over their cap was refused in 1.2 s; the test process
peaked at 138 MB (`cargo test --release -p qed-verify --lib at_the_limits -- --ignored
--nocapture`). The reading's JSON took 20.4 MB.

`qed-verify read-delta` reads one export as intake does, in an analysis child with these limits,
and prints the outcome and what the reading used. Without `--name-table-sha256` it hashes the table
and takes it as it is. `.github/workflows/export-delta.yaml` runs it on a real module of Init, on
the fixture module and on that made-up export, and writes the reader's wall time, CPU time, peak
memory, nodes walked, statement and entry bytes and the reading's size to the run's summary.

The answer either refuses the submission or reads it. A refusal is no verdict and records no run:
it has a code, a message, the constant it is about where there is one, and a next step for the
submitter (`next_step` in `delta.rs`).

| Code | When | Next step |
| --- | --- | --- |
| `export_malformed` | the bytes are not a delta export this reader takes: bad JSON, an index out of order, a reference to a later line, an `mdata` line, a name part with `«` or `»`, a header for another format, an inductive block out of order, a module that imports itself, a declaration whose `all` names one the export does not declare | write the export again with `qed-export --delta` of the environment's Lean version |
| `export_too_large` | over 16 MiB, a line over 1 MiB, over 20,000 new declarations, over 256 imports, a name, an expression, the walks, the statements or the entries over the limits above | split the module, or send the Lean source |
| `registry_closure_too_large` | the export and its registry closure together over decision 1's caps | split the module, or send the Lean source |
| `wrong_environment` | the export's Lean version or githash is not the environment's | export with the environment's Lean version |
| `unresolved_name` | a constant resolves to nothing: not in the library closure, not the submission's, not an imported entry; or an import that is neither a library module nor a registry module the submitter may see | build against the environment's library and the registry modules it imports, and export again |
| `ambiguous_name` | a constant resolves to two different declarations; a registry import that has the name of a library module; a registry module of the closure recorded under the name of a library module or of the submission's own module | as `unresolved_name` |
| `environment_mismatch` | the client's universe parameters or type for an external constant are not the ones QED holds; a registry module that imports a library module the image does not have | as `unresolved_name` |
| `name_taken` | a new name that the library image declares (outside the one allowed copy of a theorem), that an entry of the closure has, or that the namespace binds to another entry; a module with the name of a library module | rename the declaration |
| `private_name` | a new private name whose module part is not the submission's module | rename the declaration |
| `display_name_taken` | a new name whose display name is that of another new name, of a library constant, of a library private constant, of an entry of the closure, or of a name the namespace binds; except a realized private constant (below) | rename the declaration |
| `declaration_kind` | an `axiom` or `quot` line, or a statement entry that is not a theorem | remove the declaration, or send the Lean source |
| `unsafe_or_partial` | an unsafe or partial declaration, the `_unsafe_rec` of a `partial def` (whose own constant is an opaque) included, and any `_unsafe_rec` a kept declaration mentions | remove the declaration, or send the Lean source |
| `axiom_not_allowed` | a closure that rests on an axiom other than `propext`, `Classical.choice` and `Quot.sound`, on `sorryAx` outside a statement entry's proof, a statement entry whose statement rests on `sorryAx`, or a mention of a statement entry | prove it without that axiom |
| `native_decide` | `Lean.ofReduceBool` or `Lean.ofReduceNat` in a closure, or `Lean.reduceBool` or `Lean.reduceNat` in a closure, mentioned directly or through a library constant (the table's `native`) | prove it without that axiom |
| `entry_not_counted` | an imported entry that does not count in this environment | import a registry module whose entries count, or wait for the re-check |
| `cyclic` | declarations that mention each other where no kernel can add them in order | order the declarations |

ADR 0056 names no code for a name that resolves to nothing; the reader calls it `unresolved_name`.

**Two rules the owner accepted on 19 Dec 2026** (ADR 0056, decisions 2 and 4, as amended that day):

- *A realized private constant.* Lean realizes some private constants again in each module that
  needs them, under that module's private prefix: a match splitter such as
  `_private.Init.Data.List.Lemmas.0.List.filter.match_1.splitter`, which other modules of `Init`
  realize too, or an equation lemma. Their author cannot rename them, and without this rule the
  reader refuses `Init.Data.List.Lemmas` itself. A new private constant whose display name is that
  of library constants is accepted when it is the same declaration as each of them (the same kind,
  universe parameters, type hash and value hash), and every constant it mentions is a library
  constant that resolves to one declaration across the whole image, not only within the
  submission's closure. The hashes name the constants a term mentions, so the second condition
  keeps a page from printing a statement about another module's constant of the same name. A
  definition that is the same as a library definition is accepted too; one whose kind differs is
  refused.
- *The `_unsafe_rec` of a safe recursive definition.* Lean also adds `X._unsafe_rec`, a definition
  with `partial` safety (`unsafe` before), for its compiler alone when it defines `X` by recursion,
  not only for a `partial def`: `Init.Data.List.Lemmas` has `List.foldlRecOn._unsafe_rec`. When
  `X` is a safe definition and no kept declaration mentions it, the reader leaves it out of the
  canonical export, and the reading names it in `left_out_unsafe`. The `_unsafe_rec` of a
  `partial def`, whose `X` is an opaque, is refused, as decision 4 has it. A `partial def` sent
  without its `_unsafe_rec` line is read as the plain opaque it then is: both kernels check its
  value against its type, and no kernel unfolds it. No kernel sees an unsafe declaration either way.

A table of another image or environment, or a table or export QED cannot read, is no refusal: the
answer is a fault on QED's side, and the request ends without a verdict. A child that reaches its
memory or CPU limit gives no answer: `Analyzer::delta` returns the reason, and the check ends
without a verdict. The printer stops at 16,384 characters a statement and at depth 400, but some
shapes (thousands of binders, heavily shared terms) still cost it time out of proportion to their
bytes; the statement budget and the CPU limit bound that.

**A reading** gives:

- `name_table_sha256`, as the request gave it;
- the header's library imports and the registry modules of the closure;
- the export's SHA-256 and size, and the canonical export (its path, SHA-256 and size);
- `declarations`, in the canonical export's order, then the copies left out. For each: its name,
  display name, kind, universe parameters, `type_sha256`, `closure_sha256`, `statement_sha256`,
  axioms, whether it is a copy of a library theorem and whether it is left out because the closure
  holds that theorem, whether it is a statement entry, its statement as QED prints it (with binder
  kinds from the name table and the entries), and `entry`, the index of its entry in `entries`
  (none for a copy left out);
- `entries`, in the canonical export's order: each entry's `entry_sha256`, its names (the main one
  first), and the SHA-256 and size of its unit;
- with a target, the pin (decision 3): the first expected name the submission declares, and whether
  its statement, with universe parameters renamed by position, is the target's (or `Not` of it, for
  a disproof). A pin that does not hold is a verdict, not a refusal. `target_sha256` is what the
  target resolved to: a library constant's `closure_sha256`, or a statement entry's `entry_sha256`;
- what the reading used: the deepest expression, the nodes walked, the statement bytes and the
  entry bytes;
- `left_out_unsafe`, the `_unsafe_rec` definitions left out.

`Analyzer::delta` also reports the reader's wall time, CPU time and peak memory.

**Entries.** With `entries_out`, the reader writes one line for each entry, in the order of
`entries`. That file and the canonical export are complete only when the answer is a reading; after
a refusal the caller ignores them.

```json
{"entry":{"axioms":["propext"],"closure_sha256":"…","constants":[{"kind":"theorem","name":"sol","statement_sha256":"…","type_sha256":"…","value_sha256":"…"}],"copy":false,"entries":[],"environment":"v4.33.1-fc-9097e2f9","form":"qed.canonical-export/v1","kind":"theorem","levels":[],"library":[{"closure_sha256":"…","module":"Mathlib.Data.Nat.Prime.Basic","name":"Nat.Prime"}],"lines":"{\"meta\":…}\n…","statement":false},"entry_sha256":"…"}
```

`lines` is the entry's unit (see the canonical form, "Units"); `library` the library constants it
mentions, each with the module it resolved to and that constant's `closure_sha256`; `entries` the
keys of the entries it mentions, imported ones and earlier ones of the run. `entry_sha256` is the
SHA-256 of the canonical JSON (`qed_core::canonical`) of the `qed.entry/v1` object the registry keys
an entry by: `schema`, `environment`, `kind`, `levels`, `constants` (with `name`, `kind`,
`type_sha256`, `value_sha256` and `statement_sha256`), `form`, `lines_sha256` (of `lines`),
`closure_sha256`, `axioms` and `entries` as sets, `statement`, `copy`, and `library` sorted by name,
then module.
