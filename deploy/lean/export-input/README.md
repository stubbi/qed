# The export input of the counted kernels

ADR 0056, decision 5. A check of a submitted export gives each counted kernel the submission and
the entries of the registry modules it imports, in one kernel input. The submission comes as the
registry entries it would give, each a canonical export of its own (`qed.canonical-export/v1`,
docs/export-format.md, "The canonical form") in the bytes the registry would store. Each counted
kernel reads the input with a parser of its own and checks every new declaration, so the lines a
later submission imports without a check are lines both counted kernels read. Nothing here runs
until `QED_EXPORT_CHECKS` names an environment.

| Kernel | Export input | Parser |
| --- | --- | --- |
| `lean-4.33.1` | `/opt/qed-export/v4.33.1/bin/qed-leanchecker-export` | `leanchecker/QedLeancheckerForm.lean` |
| `lean4lean-4.33.1` | `/opt/lean4lean/v4.33.1/bin/qed-lean4lean-export` | `lean4lean/QedLean4leanForm.lean` |

The two parsers share no code, with each other or with the analysis child's reader. The first reads
JSON with `Lean.Json` and writes with its own walk; the second has a byte-level JSON reader of its
own that takes only the canonical spelling (keys in byte order, each once, no spaces, the escapes of
`Lean.Json.compress` and nothing else), and a writer of its own.

Each kernel's parser is named in the environment file (`export_input.parser`, with the SHA-256 of
its source file), and a check's step outputs name it (`parser`). `qed_core::listing::enough` counts
two kernels that read with one parser as one family (rule 2). The export inputs are binaries of
their own, so the module kernels and their keyed binaries (`deploy/verify/keyed-binaries.sha256`)
do not change.

## What the kernel does

Both export inputs do the same, each with its own kernel: Lean's (`Lean.Environment.replay`'s
comparison of what the kernel generated) and lean4lean's (`Lean4Lean.Replay.replay`, with its
fuel set by `--config:FIELD=N` as `qed-lean4lean` sets it).

1. It imports exactly the closure of the input's `imports` from the pinned library image on
   `LEAN_PATH`, taken as given (ADR 0058), with `finalizeImport`.
1. It imports exactly the closure of the input's `imports` from the pinned library image on
   `LEAN_PATH`, taken as given (ADR 0058), with `finalizeImport`. A closure without `Init.Prelude`
   is malformed: the environment would lack the constants every declaration rests on, and rule 4
   could not stop a unit from declaring them.
2. It adds each `entries` unit in order. Every inductive block goes to the kernel, which generates
   its constructors and recursors and compares them with the unit's (rule 3). Every other
   declaration enters without a check: an entry is only in the registry where every counted
   kernel accepted it (decision 6). Since nothing then looks up the constants it uses, each must
   be in the environment already, or the input is rejected; otherwise a later unit could give a
   constant an entry uses a meaning of its own. A theorem marked as a copy is left out where the
   environment holds the same theorem. An entry's declarations come in the canonical form's order,
   each after the declarations of its unit that it uses, as they are added one by one.
3. It adds each `submission` unit in order, every declaration to the kernel. The submission has one
   unit for each registry entry it would give, in the reader's order, each after the entries it
   uses; the kernel checks each in the environment of the units before it.

Before it adds a unit it rejects the input if the environment already holds one of the unit's
names (rule 4). After it has added a unit it rejects the input unless each constant the unit
declares is in the environment, and unless its own writer, given the constants the environment now
holds under the unit's names, writes the unit's lines byte for byte (rule 1). So a line one parser
reads otherwise than the canonical form says fails there, and a constructor or recursor line that
differs from the one the kernel generated fails as well. After the last unit it rejects the input
unless the constants the environment gained are exactly the units' constants, which it reads once.

Standard output has `ready` once the kernel may be given its input, and `checked <n> declarations`
at the end of a pass. The process runs with `LEAN_ABORT_ON_PANIC=1` and no other environment than
`LEAN_PATH` and `LEAN_SYSROOT`, so a panic ends it with a signal.

### Exit codes

| Exit | The export input | `qed-verify export-check` and the outcome's verdict |
| --- | --- | --- |
| 0 | every declaration accepted, every rule held | 0, `accepted` (only if the input was written whole) |
| 40 | the kernel or a rule rejected the input, after printing `qed-…-export found a problem in` and where | 40, `rejected` (only with that line) |
| 41 | the input is malformed, names another closure than a pool's, or a closure without `Init.Prelude` | 41, `malformed` |
| 43 | a fault after `ready`: the input unread, an import not on `LEAN_PATH`, a broken module file | 43, `crashed` |
| 64 | the arguments are no mode | 43, `crashed` |
| 1 | an exception nothing caught (Lean's own exit) | 43, `crashed` |
| a signal | a panic, a stack overflow, the CPU limit | 42, `kernel_time_limit` at the CPU limit, else 43, `crashed` |

`qed-verify export-check` also exits 44 when the slot refused the request before the kernel read
it (`refused`), 45 when `QED_EXPORT_CHECKS` does not name the environment, and 46 on an error before
any outcome. Lean exits with 40 only where the export input returns it, so a worker that reads 40
as a rejection never takes a fault for one; clap's usage error is 2, a Rust panic 101.

    qed-leanchecker-export                     # a cold slot, and the one-shot step command
    qed-leanchecker-export --pool MODULE...    # a pool's slot: the closure is finalized first
    qed-leanchecker-export --generic MODULE... # a generic slot: module files read first
    qed-leanchecker-export --rewrite           # read each unit and write it back, no kernel
    qed-lean4lean-export --config:whnf=1000000000 --config:lazyDelta=1000000000 [the same modes]

## The kernel input, `qed.kernel-input/v1`

UTF-8 lines, each ended by a line feed. Line 1 is the header:

```json
{"format":"qed.kernel-input/v1","imports":[["Mathlib","Data","Nat","Prime","Basic"],["Init"]],"units":3}
```

`imports` are the library modules the kernel imports, each as its name's parts, in the order it
imports them: the submission's library imports, then those of each registry module of its closure.
`units` is the number of units that follow. Each unit is a header line and then its lines:

```json
{"copies":[],"form":"qed.canonical-export/v1","kind":"entries","lines":41}
```

`kind` is `entries` or `submission`: the `entries` units come first, then one or more `submission`
units, and the last unit is a `submission` unit. `lines` is the number of lines of the unit, a
canonical export with its meta line. `copies` are the ordinals, from 0, of the unit's declaration
lines that are marked as copies of a library theorem (decision 2); a `submission` unit marks none.
Every header is spelled exactly as here: keys sorted, no spaces, and the kernel refuses another
spelling.

Each registry entry is a unit of its own, in the order of the closure: each registry module after
the modules it imports, and its entries in the module's order. So is each entry of the submission,
in the request's order.

## The slot request, `qed.kernel-request/v1`

What a slot reads at its lease and the one-shot step reads from a file
(`crates/qed-verify/src/kernel_export.rs`, `KernelRequest`):

```json
{"schema":"qed.kernel-request/v1","environment":"v4.33.1-fc-9097e2f9",
 "library":{"image_digest":"sha256:…","name_table_sha256":"…"},
 "submission":{"module":"Lt.Erdos.P13","entries":[{"name":"Erdos.p13","entry_sha256":"…",
   "form":"qed.canonical-export/v1","lines_sha256":"…","copy":false,"lines":["{\"meta\":…}","…"]}]},
 "imports":[{"library":"Mathlib.Data.Nat.Prime.Basic"},{"registry":"<hash>"}],
 "registry_modules":[{"hash":"<hash>","module":"Lt.Erdos.P12","environment":"v4.33.1-fc-9097e2f9",
   "image_digest":"sha256:…","imports":[{"library":"Mathlib.Data.Nat.Prime.Basic"}],
   "entries":[{"name":"Erdos.p12","entry_sha256":"…","form":"qed.canonical-export/v1",
     "lines_sha256":"…","copy":false,"lines":["…"]}]}]}
```

An entry's `lines` are its stored `lines` split at their line feeds, and `lines_sha256` is the
SHA-256 of the lines, each followed by a line feed: the SHA-256 of the stored string. Imports are
`qed_core::registry_entries::Import`. A registry module's `hash` is its `qed.registry-module/v1`
hash as the registry takes it (`qed_core::registry_entries::ModuleKey`): environment, library
image, Lean module name, imports, and each entry's `entry_sha256` and `lines_sha256`, in order.
Before its kernel reads anything the slot refuses the request (`request_*` codes) unless: the
environment, image digest and name table are the slot's; every hash holds; no line is over 1 MiB
or holds a line break; every entry has lines; the submission has at least one entry, at most 16 MiB
of lines, and a Lean module name QED accepts; the entries of the closure are at most 16 MiB
together; no two registry modules record one Lean module name; and the registry modules are
exactly the closure, with no cycle. The slot walks the closure with a stack of its own, so a long
chain of modules cannot exhaust its thread's stack.

## The outcome, `qed.kernel-outcome/v1`

Besides the verdict, the exit code or signal, the CPU, memory and wall time, and the end of what
the kernel wrote, the outcome names what the kernel read (`KernelInput`):

- `input_sha256`: the SHA-256 of the kernel input's bytes;
- `export_sha256`: the SHA-256 of the submission's lines the kernel read, each entry's in order;
- `entry_lines_sha256`: the SHA-256 of each submission unit's lines, in order;
- `registry_module_sha256`: the `qed.registry-module/v1` hash of the module those units make with
  the request's environment, image, Lean module name and imports.

A counted kernel step names `registry_module_sha256` in its outputs, and the registry takes a
module from a run only under that hash (`qed_core::registry_entries::RunFacts`), so every entry it
stores has lines both counted kernels checked. A step that names a registry module and no `parser`
counts no kernel (`qed_core::listing::counted_kernels`).

## Tests

`export-verdicts.sh` runs every case of `deploy/lean/replay/same-verdicts.sh` that can be written as
a kernel input, with the verdict the module path gives it, and the attack corpus of decision 5:
forged constructors and recursors, new and as entries; names outside the closure; a `rfl` across an
image change; unsafe declarations; malformed and non-canonical lines; a submission as one unit for
each entry, and entries after it; an entry that uses a constant the environment does not hold; a
closure without `Init.Prelude`; an import that is not on `LEAN_PATH`, which must end with exit 43
and no report; and the slot modes. The image
build runs it on each export input as it is built, and on both together once the second is, so an
export input that judges a case otherwise, or otherwise than the other, stops the build.
`qed-canonical-dump` writes its kernel inputs from compiled fixtures with `qed-leanchecker-export`'s
writer; it is test tooling and no verdict reads it.

`differential.sh` tests the two parsers against each other and against the canonical form. Every
base input (four, from the fixtures) must come back byte for byte from each export input's
`--rewrite`. Then `qed-canonical-dump --mutants` makes 150 mutants of each base's submission, one
change each (a digit, a literal, a key, a binder kind, a spelling the canonical form does not have,
a line removed, repeated or moved), and the two must agree on each: both write the mutant back as it
is, or neither does. On every tenth mutant they must also agree on the kernel's verdict, and each
must exit with a verdict (0, 40 or 41), never with a fault. The image build runs it after both
export inputs are built.
