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

## The reading, `qed.delta-reading/v1`

The reader runs in the analysis child of stubbi/qed#318 (`crates/qed-verify/src/pipeline/analyze.rs`),
which limits its own address space (`QED_ANALYSIS_MEMORY_MIB`, 1 GiB by default) and, for this
kind, its CPU to 5 s (ADR 0056, decision 1). It never runs anything from the export.

The request (`DeltaRequest`, sent as `Ask::Delta`; `Analyzer::delta` in the worker) names the
delta export's path, the name table's path, the image's digest and the environment the table's
header must name, the environment's Lean version and githash, which header imports are registry
modules (module name to registry module hash), every registry module of the submission's closure
with its entries, the theorems that are statement entries, the pair's target if any, and where to
write the canonical export. The worker looks the registry modules up before it starts the child.
The reader takes them through the `Registry` trait of `crates/qed-verify/src/delta.rs`, which has
one method, `module(hash)`; the child uses `InMemoryRegistry` over the request's modules, and the
registry (ADR 0056, decision 6) implements the trait over its store, returning only modules the
submitter may see. A `RegistryEntry` holds what the reader resolves, compares and prints with: the
name, kind, universe parameters, type, closure, statement and (for a theorem) value hashes, binder
kinds, axioms, whether it is a copy or a statement entry, and why it does not count, if it does not.

The reader works in this order, and the first rule a submission breaks is the refusal it gets:
the limits on the bytes, lines, imports, declarations and depth; the imports (library modules by
name, registry modules by the request's map); the registry closure and its entries; each `extern`
line against the library closure and the entries; the new names; the axioms; the order of the
declarations; the canonical export and the closure's size; the printed statements; the pin.
The deepest expression it takes is 10,000, chosen here: the printer stops at depth 400 and every
walk of the reader is iterative, so this only bounds the work of one expression.

`qed-verify read-delta` reads one export as intake does, in an analysis child with these limits,
and prints the outcome and what the reading used. `.github/workflows/export-delta.yaml` runs it on
a real module of Init and on the fixture module, and writes the reader's wall time, CPU time and
peak memory to the run's summary.

The answer either refuses the submission or reads it. A refusal is no verdict and records no run:
it has a code, a message and, where there is one, the constant it is about.

| Code | When |
| --- | --- |
| `export_malformed` | the bytes are not a delta export this reader takes: bad JSON, an index out of order, a reference to a later line, an `mdata` line, a name part with `«` or `»`, a header for another format |
| `export_too_large` | over 16 MiB, a line over 1 MiB, over 20,000 new declarations, over 256 imports, or an expression nested deeper than the reader follows |
| `registry_closure_too_large` | the export and its registry closure together over decision 1's caps |
| `wrong_environment` | the export's Lean version or githash is not the environment's |
| `unresolved_name` | a constant resolves to nothing: not in the library closure, not the submission's, not an imported entry; or an import that is neither a library module nor a registry module the submitter may see |
| `ambiguous_name` | a constant resolves to two different declarations |
| `environment_mismatch` | the client's type for an external constant is not the one QED holds |
| `name_taken` | a new name that the library image declares (outside the one allowed copy of a theorem), or that an entry of the closure has |
| `private_name` | a new private name whose module part is not the submission's module |
| `display_name_taken` | a new name whose display name is that of a library constant, a library private constant's display name, or an entry of the closure; except a new private constant that is the same declaration (kind, universe parameters, type hash and value hash) as each library constant it prints as |
| `declaration_kind` | an `axiom` or `quot` line, or a statement entry that is not a theorem |
| `unsafe_or_partial` | an unsafe or partial declaration, the `_unsafe_rec` of a `partial def` (whose own constant is an opaque) included, and any `_unsafe_rec` a kept declaration mentions |
| `axiom_not_allowed` | a closure that rests on an axiom other than `propext`, `Classical.choice` and `Quot.sound`, on `sorryAx` outside a statement entry's proof, or a mention of a statement entry |
| `native_decide` | `Lean.ofReduceBool` or `Lean.ofReduceNat` in a closure, or a mention of `Lean.reduceBool` or `Lean.reduceNat` |
| `entry_not_counted` | an imported entry that does not count in this environment |
| `cyclic` | declarations that mention each other where no kernel can add them in order |

Lean also adds `X._unsafe_rec`, a definition with `partial` safety (`unsafe` before), for its
compiler alone when it defines `X` by recursion, not only for a `partial def`:
`Init.Data.List.Lemmas` has `List.foldlRecOn._unsafe_rec`. When `X` is a safe definition and no kept declaration mentions it,
the reader leaves it out of the canonical export, and the reading names it in `left_out_unsafe`.
The `_unsafe_rec` of a `partial def`, whose `X` is an opaque, is refused, as decision 4 has it.
No kernel sees an unsafe declaration either way.

The exception to `display_name_taken` is not in ADR 0056's text either. Lean realizes some private
constants again in each module that needs them, under that module's private prefix: a match
splitter such as `_private.Init.Data.List.Lemmas.0.List.filter.match_1.splitter`, which other
modules of `Init` realize too, or an equation lemma. Their author cannot rename them, and without
the exception the reader refuses `Init.Data.List.Lemmas` itself. Such a constant prints as the
library's and is the same declaration, so a page that prints it says nothing false.

A table of another image or environment, or a table or export QED cannot read, is no refusal: the
answer is a fault on QED's side, and the request ends without a verdict. A child that reaches its memory or CPU
limit gives no answer: `Analyzer::delta` returns the reason, and the check ends without a verdict.
The printer stops at 16,384 characters a statement and at depth 400, but some shapes (thousands of
binders, heavily shared terms) still cost it time out of proportion to their bytes; the CPU limit
bounds that.

A reading gives the canonical export (its path, SHA-256 and size) and, for each new declaration, its
name, display name, kind, universe parameters, `type_sha256`, `closure_sha256`,
`statement_sha256`, axioms, whether it is a copy of a library theorem and whether it is left out
because the closure holds that theorem, whether it is a statement entry, and its statement as QED
prints it, with binder kinds from the name table and the entries. With a target it gives the pin
(decision 3): the first expected name the submission declares, and whether its statement, with
universe parameters renamed by position, is the target's (or `Not` of it, for a disproof). A pin
that does not hold is a verdict, not a refusal. `Analyzer::delta` also reports the reader's wall
time, CPU time and peak memory.
