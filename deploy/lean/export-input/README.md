# The export input of the counted kernels

ADR 0056, decision 5. A check of a submitted export gives each counted kernel the submission's
canonical export (`qed.canonical-export/v1`, docs/export-format.md, "The canonical form") and the
entries of the registry modules it imports, in one kernel input. Each counted kernel reads it with
a parser of its own and checks every new declaration. Nothing here runs until `QED_EXPORT_CHECKS`
names an environment.

| Kernel | Export input | Parser |
| --- | --- | --- |
| `lean-4.33.1` | `/opt/qed-export/v4.33.1/bin/qed-leanchecker-export` | `leanchecker/QedLeancheckerForm.lean` |

Each kernel's parser is named in the environment file (`export_input.parser`, with the SHA-256 of
its source file), and a check's step outputs name it (`parser`). `qed_core::listing::enough` counts
two kernels that read with one parser as one family (rule 2). The export inputs are binaries of
their own, so the module kernels and their keyed binaries (`deploy/verify/keyed-binaries.sha256`)
do not change.

## What the kernel does

1. It imports exactly the closure of the input's `imports` from the pinned library image on
   `LEAN_PATH`, taken as given (ADR 0058), with `finalizeImport`.
2. It adds each `entries` unit in order. Every inductive block goes to the kernel, which generates
   its constructors and recursors and compares them with the unit's (rule 3). Every other
   declaration enters without a check: an entry is only in the registry where every counted
   kernel accepted it (decision 6). A theorem marked as a copy is left out where the environment
   holds the same theorem.
3. It adds the `submission` unit: every declaration to the kernel.

Before it adds a unit it fails if the environment already holds one of the unit's names (rule 4).
After it has added a unit it fails unless the constants the environment gained are exactly the
unit's, and unless its own writer, given the constants the environment now holds under the unit's
names, writes the unit's lines byte for byte (rule 1). So a line one parser reads otherwise than
the canonical form says fails there, and a constructor or recursor line that differs from the one
the kernel generated fails as well.

Exit codes: 0 when every declaration was accepted and every rule held; 1 when the kernel or a rule
rejected the input; 2 when the input is malformed, or names another closure than the one a pool's
slot imported. Standard output has `ready` once the kernel may be given its input, and
`checked <n> declarations` at the end of a pass.

    qed-leanchecker-export                     # a cold slot, and the one-shot step command
    qed-leanchecker-export --pool MODULE...    # a pool's slot: the closure is finalized first
    qed-leanchecker-export --generic MODULE... # a generic slot: module files read first
    qed-leanchecker-export --rewrite           # read each unit and write it back, no kernel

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
submission marks none. Every header is spelled exactly as here: keys sorted, no spaces, and the
kernel refuses another spelling.

Each registry entry is a unit of its own, in the order of the closure: each registry module after
the modules it imports, and its entries in the module's order.

## The slot request, `qed.kernel-request/v1`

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

`export-verdicts.sh` runs every case of `deploy/lean/replay/same-verdicts.sh` that can be written as
a kernel input, with the verdict the module path gives it, and the attack corpus of decision 5:
forged constructors and recursors, new and as entries; names outside the closure; a `rfl` across an
image change; unsafe declarations; malformed and non-canonical lines; and the slot modes. The image
build runs it, so an export input that judges a case otherwise stops the build. `qed-canonical-dump`
writes its kernel inputs from compiled fixtures with `qed-leanchecker-export`'s writer; it is test
tooling and no verdict reads it.
