# 0028: The registry is the source of library modules

Status: proposed, 7 Dec 2026. Builds on ADR 0005, 0008, 0019, 0021, 0023 (#168) and 0026 (#174).
ADR 0030 decides how library runs work in the cluster, and ADR 0031 how library modules reach
steps and users. The order of work for all three is #175; it replaces item 6 of ADR 0025's (#158).

## Context

- **Today.** The manual `Library images` workflow builds each library environment from a reviewed
  recipe on a hosted runner (ADR 0019). Draft #152 (ADR 0020) takes Mathlib's published build cache
  for a benchmark. Runs take the library's modules as given, so nothing they declare is listed
  (ADR 0021, decision 3; `crates/qed-core/src/listing.rs:86`).
- **Module records.** #168 records challenge modules under `qed.module-key/v1`: one file,
  `out.olean`, and at most 64 imports (`crates/qed-core/src/module.rs:17-24` on its branch).
- **The library.** At the pins of `v4.33.1-fc-9097e2f9` the headers name 8,312 Mathlib and 2,187
  Formal Conjectures modules. All Mathlib modules and the 1,901 problem modules use the module
  system. Lean writes such a module as `.olean`, `.olean.server`, `.olean.private`, `.ir.sig` and
  `.ir` (v4.33.1 `src/Lean/Environment.lean:1901-1915`). A root without the module system, as every
  QED run module is, imports the private and IR parts (`:2093-2125`, `:2190`); `leanchecker`
  replays the private part (`src/LeanChecker.lean:30-33`).

## Decision

QED builds, checks and records every library module it uses, and its runs take compiled modules
only from those records. ADR 0030 says how the builds run; this ADR says what is recorded, what a
check is, and when a run may list on top of the records.

### 1. What is recorded

1. **A package version** is a package at one commit, built with one toolchain against one version of
   each dependency. Its build key is the SHA-256 of the RFC 8785 JSON of `qed.package-build/v1`,
   package, repository, commit, `lean_sha256` and each dependency's manifest SHA-256. Every closure
   that needs a build key shares the one package version built for it. The toolchain's modules
   (`Init`, `Std`, `Lean`, `Lake`) are a package version too, taken from the checksum-pinned release
   and checked like the rest.
2. **The manifest** (`qed.package-version/v1`, RFC 8785 JSON, named by its SHA-256) holds the
   build's inputs and outputs: package, repository, commit, toolchain, `lean_sha256`, build key,
   dependency manifests, mount path; each file's path, mode, SHA-256, size, Lake hash and role
   (`module`, a part Lean reads; `lake`: `.ilean`, `.c`, `.trace`; `js`; `source`); each module's
   name, key, parts and imports as `qed-modcheck` reported them. It names no run, date, mtime or
   verdict. The package run's attestation names the manifest, never the reverse.
3. **Module records** gain one record per package version and module, with its parts and the key
   `qed.module-key/v2`: #168's fields with `environment` the toolchain's core environment,
   `environment_image` empty, and `imports` replaced by `closure_sha256`, the SHA-256 of the sorted
   list of every module of its closure with each part's SHA-256. Two builds of one key may differ in
   bytes; both are kept.
4. **Checks.** A record holds `qed-modcheck`'s result and each counted kernel's, each with the
   binary's SHA-256 and arguments, the step and the package run. A replay by a new binary is a
   package run of its own that adds checks to the same records.
5. **Blobs** live in the artifacts bucket under `sha256/<two hex>/<hex>`, beside every log and
   export. Nothing removes them, so nothing enters unchecked, and the bucket gets a backup with a
   restore drill before any environment depends on it (stubbi/cloud
   `deploy/apps/qed/README.md:383-388`).

### 2. Which files may be recorded

The kernels and `lean -o` load a module's parts by name, from the first search-path entry that
holds a directory `<Root>` or a file `<Root>.olean` (`src/Lean/Util/Path.lean:61-65`). Under Lake,
`lean --setup` loads the part paths `setup.json` names (`Environment.lean:2231-2236`), which
happens only inside a build whose output is checked afterwards. So the trusted side refuses:

- a compiled Lean file or a Lean module's trace in the checkout (ADR 0005, decision 1); a tracked
  file the build changed, ProofWidgets' JavaScript aside; a source the commit lacks; a module
  without a source; a module root of the toolchain or of another package of the closure
  (ADR 0005, decision 3);
- a link other than `.lake/packages/<dependency>` to that dependency; a special file; a mode other
  than 0644 for files and 0755 for directories; a name with a newline or starting with `.wh.`; a
  file over 1 GiB; more than 500,000 files; `node_modules`, executables, native libraries, `.ltar`.

Left out: `.lake/config/<index>/`, which each workspace writes for itself and no search path holds
(`src/lake/Lake/Load/Config.lean:83-84`); `<Module>.setup.json`, written only to compile
(`Config/Module.lean:128-129`); `.hash` files, which QED writes from the manifest. ProofWidgets'
tracked JavaScript and its traces (`widget/js/*.js`, `widget/js/lake.trace`,
`widget/package-lock.json.trace` at `4be2e3d5`) are rebuilt from source, with role `js`. ProofWidgets
embeds them with `include_str`, so they reach importers as string constants, which the kernels
replay like any other.

### 3. What a check is

1. **`qed-modcheck`** (ADR 0005, decision 5) checks each module's names and constants and, new, its
   parts: one `.olean`, or all five parts with the first marked module-system and the same imports
   in each, as Lake requires (`src/lake/Lake/Build/Module.lean:812-823`). This closes ADR 0005,
   decision 4 for library modules. It reports each module's imports and Lake hashes.
2. **A kernel batch** is one process that imports once (ADR 0026) and replays each module against
   exactly the import state a process of its own would build (`Imports.state` in #174). Its modules
   count as accepted only when it exits 0; a failing batch is split until each failing module
   stands alone.
3. **Reuse.** A kernel's result on a module is a function of its binary, its arguments (the
   profile's argv for that kernel, `crates/qed-verify/src/env.rs:42-45`), the module's bytes and its
   closure's bytes, given that import state; `qed-modcheck`'s, of its binary and the module's
   bytes. A check is reused exactly when these match. Each package version is built from source in
   full. Keys cascade: 10 random changed Mathlib modules reach a median 66% of Mathlib, 50 reach 94%
   (headers' import graph, 200 draws), and any change reaches all 1,901 problem modules.
4. **Stable kernel binaries.** Each verifier image builds lean4lean today, and nine verifier
   releases were pinned between 6 and 7 Dec. A counted kernel's binary is built once per kernel
   source and pinned by SHA-256 in the verifier recipe, so a release that does not change a
   kernel's source keeps its SHA-256, and its checks keep counting; a test fails when a release
   changes a counted kernel's SHA-256 without changing its source pin. A real kernel change replays
   every held version (2.3 to 6.9 h for Mathlib, #175), and listings on the new kernel wait.

### 4. When a run lists

The worker takes a run's closure from the imports `qed-modcheck` reported for the run's modules and
every library module, never from headers a build wrote. Each module of it, toolchain modules
included, needs a `qed-modcheck` pass and an acceptance by each counted kernel. A check counts only
when:

- the module's part SHA-256s and `closure_sha256` equal those in the run's admitted manifests;
- its binary's SHA-256 and arguments equal that tool's in the listing run's verifier release.
  Profiles name kernels, not hashes (`crates/qed-verify/src/env.rs:38-70`), so the worker takes the
  hashes from the tool table of the image digest each Job ran, recorded when the Job was created
  (ADR 0030), never from a pod. A check by a binary a later release changed no longer counts;
- its package run is sealed under a signed head; a batch result recorded earlier counts from then.

The run's attestation names the package runs behind those checks, per kernel. A module a kernel
rejected stays in the image (ADR 0031); a run whose closure holds it lists nothing, and its record
says why. No listing in a registry environment rests on a duplicate theorem that a counted kernel
skipped (#176, below).

### 5. One writer per run

A package run has one driving worker at a time, because two drivers could let the kernels check
bytes Y while the records accept the sealed bytes X. These must each have one writer: the run's
step state, its seal (the hash list the records rest on), batch results, the records, and the tree
on the run's volume after the seal. Every database write of a library run carries the run's fencing
token and fails with an older one. Writes outside the database, Jobs and uploads, are fenced as
ADR 0030 decides. Content addressing makes a write under `sha256/` safe from any writer whose bytes
match their key.

### 6. The trust boundary

The trusted side reads more than `docs/verification.md` (lines 18 to 25) allows today: the hash
lists of `seal:hash` and `admit` (ADR 0030, 0031), and the imports and Lake hashes `qed-modcheck`
reports. Each comes from a pod that runs only QED's code on read-only files, is bounded, and is read
in pages. The pull requests that add them amend that section.

### 7. Why this is sound

A package's build writes its own tree only; `qed-modcheck` checks each module's names, constants and
parts, and each counted kernel replays its private part on top of its imports as Lean's import
reads them. By induction over the import graph, each constant a QED run loads was checked by every
counted kernel, within "What a run takes as given", and section 4 ties those bytes to the bytes the
run loads. The build decides only the link from source to module (ADR 0023). ADR 0008, section 5
kept builds off the Lean pool so that modules came from a signed build; with every module
replayed, the builder is trusted for that link only.

### 8. The old path ends

- **ADR 0019's builds** end once a registry environment replaces `v4.33.1-fc-9097e2f9`, after its
  last image is compared byte for byte with the registry's files; ADR 0008 and 0019 are amended.
- **ADR 0020, #152** stays a benchmark-only departure; nothing in the registry comes from it.
- **#158** is superseded by records keyed by content and named per kernel in each attestation.

## What a run takes as given

Amends ADR 0021's section of that name once runs list from records. A listing in a registry
environment means each constant of the run's closure had its type and value checked by every
counted kernel, except constants marked unsafe or partial, which `Lean.Replay` skips (v4.33.1
`src/Lean/Replay.lean:179-181`). `leanchecker` also skips a theorem that matches one already loaded
by name, type and universes (`Replay.lean:88-96`), while import may keep the later copy
(`Environment.lean:2336-2342`); lean4lean at 61ff34d adds it and fails
(`Lean4Lean/Replay.lean:189`). A run module can be such a duplicate too: it can redeclare a theorem
whose library proof is `sorry` with a value free of axioms. Until #176's check exists, no run in a
registry environment lists.

Still taken as given: environment extension entries and IR, which no kernel checks; Lean's reader
of compiled files, which does not validate them (ADR 0005, Consequences), so a crafted file controls
the process that reads it, and it now reads files any package build wrote; the kernels and
`qed-modcheck`, by SHA-256; the link from source to bytes; the toolchain release's files as bytes.

## Open questions

- **Same bytes.** Whether Lean writes the same bytes for the same inputs, which decides whether
  checks carry over across versions; the first Mathlib build compares its files with ADR 0019's.
- **Exported parts.** Whether the counted kernels can replay the exported parts that module-system
  projects outside QED load; until then the API says no kernel checked them.
- **lean4lean and module-system duplicates.** lean4lean rejects a legitimate module-system
  duplicate (`alreadyDeclared`). The first replay of Mathlib counts how many modules that rejects.

## Consequences

- Library runs list once #176's check exists; ADR 0005, decision 2 holds without a departure once
  the source-built image is withdrawn. Counts on the site come from these records.
- Only a change to a counted kernel's source replays the held versions; other verifier releases
  keep every check.
