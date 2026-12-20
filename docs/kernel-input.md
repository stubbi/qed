# The export input of the counted kernels

ADR 0056, decision 5. A check of a submitted export gives each counted kernel the submission's
canonical export (`qed.canonical-export/v1`, docs/export-format.md, "The canonical form") and the
entries of the registry modules it imports, in one kernel input. Each counted kernel reads it with
a parser of its own and checks every new declaration. Nothing here runs until `QED_EXPORT_CHECKS`
names an environment.

| Kernel | Export input | Parser |
| --- | --- | --- |
| `lean-4.33.1` | `/opt/qed-export/v4.33.1/bin/qed-leanchecker-export` | `deploy/lean/export-input/leanchecker/QedLeancheckerForm.lean` |
| `lean4lean-4.33.1` | `/opt/lean4lean/v4.33.1/bin/qed-lean4lean-export` | `deploy/lean/export-input/lean4lean/QedLean4leanForm.lean` |

The two parsers share no code, with each other or with the analysis child's reader. The first reads
JSON with `Lean.Json` and writes with its own walk; the second has a byte-level JSON reader of its
own that takes only the canonical spelling (keys in byte order, each once, no spaces, the escapes of
`Lean.Json.compress` and nothing else), and a writer of its own.

Each kernel's parser is named in the environment file (`export_input.parser`, with the SHA-256 of
its source file), and a check's step outputs name it (`parser`). `qed_core::listing::enough` counts
two kernels that read with one parser as one family (rule 2). The export inputs are binaries of
their own. The module kernels keep their existing digests. The release smoke test also compares
both installed export inputs with their own pins in `deploy/verify/keyed-binaries.sha256`.

## What the kernel does

Both export inputs do the same, each with its own kernel: Lean's (`Lean.Environment.replay`'s
comparison of what the kernel generated) and lean4lean's (`Lean4Lean.Replay.replay`, with its
fuel set by `--config:FIELD=N` as `qed-lean4lean` sets it).

1. It imports exactly the closure of the input's `imports` from the pinned library image on
   `LEAN_PATH`, taken as given (ADR 0058), with `finalizeImport`.
2. It adds each `entries` unit in order. Every inductive block goes to the kernel, which generates
   its constructors and recursors and compares them with the unit's (rule 3). Every other
   declaration enters without a check: an entry is only in the registry where every counted
   kernel accepted it (decision 6). A theorem marked as a copy is left out where the environment
   holds the same theorem. An entry's declarations must come in the canonical form's order, each
   after the declarations of its unit that it uses, as they are added one by one; an entry out of
   that order fails with the kernel's unknown constant.
3. It adds the `submission` unit: every declaration to the kernel, which takes them in any order.

Before it adds a unit it fails if the environment already holds one of the unit's names (rule 4).
After it has added a unit it fails unless the constants the environment gained are exactly the
unit's, and unless its own writer, given the constants the environment now holds under the unit's
names, writes the unit's lines byte for byte (rule 1). So a line one parser reads otherwise than
the canonical form says fails there, and a constructor or recursor line that differs from the one
the kernel generated fails as well.

The Lean programs exit 0 when every declaration was accepted and every rule held. They reserve
exit 10 for an explicit rejection by the kernel or a rule. Exit 2 means the input is malformed
or names another closure than the one a pool's slot imported. Lean exits 1 on an uncaught
exception, for example when it cannot load a library module. That gives no verdict.

The one-shot command `qed-verify export-check` translates the child's exit 10 to exit 1 and
its uncaught exception to exit 5. The worker reads the command's exit status. The Lean programs
print `ready` once they can read their input and `checked <n> declarations` at the end of a pass.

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

`kind` is `entries` for every unit but the last and `submission` for the last. `lines` is the
number of lines of the unit, a canonical export with its meta line. `copies` are the ordinals, from
0, of the unit's declaration lines that are marked as copies of a library theorem (decision 2); the
submission marks none. In `qed.kernel-request/v1`, a copied registry entry is restricted to its meta
line and one theorem declaration, so its only possible ordinal is 0. A later request schema may
carry an authenticated ordinal for a copied theorem with dependency declarations. Every header is spelled exactly as here: keys sorted, no spaces, and the
kernel refuses another spelling.

Each registry entry is a unit of its own, in the order of the closure: each registry module after
the modules it imports, and its entries in the module's order.

## The slot request, `qed.kernel-request/v1`

The one-shot Kubernetes worker uses `qed-verify export-check --request /dev/stdin` with
`--env /opt/qed/environments/env-v4.33.1-core.json` and `--library-id v4.33.1-fc-9097e2f9`.
The worker supplies the kernel name, image digest, name-table SHA-256 and CPU limit as command
arguments. The pod binds the verifier's own core profile to that image's `library.json`.
This mode requires direct library imports and an empty registry closure. It accepts the
canonical spelling of quoted library components, so `FormalConjectures.ErdosProblems.«1»`
becomes `["FormalConjectures","ErdosProblems","1"]`.

What a slot reads at its lease and the one-shot step reads from a file
(`crates/qed-verify/src/kernel_export.rs`, `KernelRequest`):

```json
{"schema":"qed.kernel-request/v1","environment":"v4.33.1-fc-9097e2f9",
 "library":{"image_digest":"sha256:…","name_table_sha256":"…"},
 "export":{"form":"qed.canonical-export/v1","sha256":"…","lines":["{\"meta\":…}","…"]},
 "imports":[{"module":"Mathlib.Data.Nat.Prime.Basic"},{"module":"Lt.Erdos.P12","registry":"<hash>"}],
 "registry_modules":[{"hash":"<hash>","module":"Lt.Erdos.P12","environment":"v4.33.1-fc-9097e2f9",
   "imports":[{"module":"Mathlib.Data.Nat.Prime.Basic"}],
   "entries":[{"name":"Erdos.p12","entry_sha256":"…","form":"qed.canonical-export/v1",
     "lines_sha256":"…","copy":false,"lines":["…"]}]}]}
```

`export.sha256` and each entry's `lines_sha256` are the SHA-256 of the lines, each followed by a
line feed. A registry module's `hash` is the SHA-256 of the canonical JSON of
`{"schema":"qed.registry-module/v1","environment","module","imports","entries":[{"name","entry_sha256","form","lines_sha256","copy"}]}`
(`registry_module_sha256`). Before its kernel reads anything the slot refuses the request
(`request_*` codes) unless: the environment, image digest and name table are the slot's; every hash
holds; no line is over 1 MiB or holds a line break; the export is at most 16 MiB and the entries of
the closure at most 16 MiB together; every registry import is in the request under the name its
module records; and the registry modules are exactly the closure, with no cycle.

## Tests

`deploy/lean/export-input/export-verdicts.sh` runs every case of `deploy/lean/replay/same-verdicts.sh` that can be written as
a kernel input, with the verdict the module path gives it, and the attack corpus of decision 5:
forged constructors and recursors, new and as entries; names outside the closure; a `rfl` across an
image change; unsafe declarations; malformed and non-canonical lines; and the slot modes. The image
build runs it on each export input as it is built, and on both together once the second is, so an
export input that judges a case otherwise, or otherwise than the other, stops the build.
`qed-canonical-dump` writes its kernel inputs from compiled fixtures with `qed-leanchecker-export`'s
writer; it is test tooling and no verdict reads it.

`deploy/lean/export-input/differential.sh` tests the two parsers against each other and against the canonical form. Every
base input (four, from the fixtures) must come back byte for byte from each export input's
`--rewrite`. Then `qed-canonical-dump --mutants` makes 150 mutants of each base's submission, one
change each (a digit, a literal, a key, a binder kind, a spelling the canonical form does not have,
a line removed, repeated or moved), and the two must agree on each: both write the mutant back as it
is, or neither does. On every tenth mutant they must also agree on whether the kernel accepts it.
An unexpected exit in either mode stops the build, even if both programs fail the same way.
The image build runs it after both export inputs are built.
