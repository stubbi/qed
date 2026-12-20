# 0028: The registry is the source of library modules

Status: proposed, 7 Dec 2026; revised for arbitrary dependency resolution.
Builds on ADR 0005, 0008, 0019, 0021, 0023 (#168) and 0026 (#174).
ADR 0030 decides how library runs work in the cluster, and ADR 0031 how library modules reach
steps and users. The order of work for all three is #175; it replaces item 6 of ADR 0025's (#158).

## Context

- **Today.** The manual `Library images` workflow builds each library environment from a reviewed
  recipe on a hosted runner (ADR 0019). Draft #152 (ADR 0020) takes Mathlib's published build cache
  for a benchmark. Runs take the library's modules as given, so nothing they declare is listed
  (ADR 0021, decision 3; `counted_kernels` in `crates/qed-core/src/listing.rs`).
- **Module records.** #168 records challenge modules under `qed.module-key/v1`: one file,
  `out.olean`, and at most 64 imports (`crates/qed-core/src/module.rs:17-24` on its branch).
- **The first large workload.** At the pins of `v4.33.1-fc-9097e2f9` the headers name 8,312
  Mathlib and 2,187 Formal Conjectures modules. All Mathlib modules and the 1,901 problem modules use the module
  system. Lean writes such a module as `.olean`, `.olean.server`, `.olean.private`, `.ir.sig` and
  `.ir` (v4.33.1 `src/Lean/Environment.lean:1901-1915`). A root without the module system, as every
  QED run module is, imports the private and IR parts (`:2093-2125`, `:2190`); `leanchecker`
  replays the private part (`src/LeanChecker.lean:30-33`).

## Decision

QED builds, checks and records every library module it uses, and registry runs take compiled
modules only from those records. Mathlib and Formal Conjectures are large pilot workloads.
Neither has special status in the resolver, build keys, checks or delivery. A submission with
only the toolchain, or with previously unseen packages unrelated to Mathlib, follows the same
rules. ADR 0030 says how builds run; ADR 0031 resolves and delivers exact admitted dependencies.

The first general registry route supports public, redistributable, source-only pure Lean
packages with qualified toolchains and build profiles. Arbitrary Lean projects, including
other source schemes, generated sources, foreign code, native artifacts and private
dependencies, are the intended scope. Each additional build and delivery profile needs its
own declared inputs, sandbox policy, artifact rules and measured qualification. Until then,
a request that needs an unsupported profile or private delivery stays pending or unsupported
with a recorded reason. The existing source-built pilot remains a bridge, not an implicit
dependency or an exception for new closures.

### 1. What is recorded

1. **Build identity.** The package build key is SHA-256 of RFC 8785 canonical JSON with schema
   `qed.package-build/v2`. It names:
   - `package`, `repository`, `commit`, `subdirectory` and `source_tree_sha256`:
     the canonical Git source identity, immutable commit and canonical relative package
     subdirectory (empty at the repository root). The tree manifest binds every fetched
     file the build can read, including those outside its subdirectory, by path, kind,
     mode, link target where allowed, size and SHA-256 where applicable. Other source
     schemes need a versioned immutable source identity;
   - `toolchain_manifest_sha256`, the full `qed.lean-toolchain/v1` digest, and
     `platform` (OS, architecture and variant). The toolchain manifest binds the Lean Git
     hash, exact Lean and Lake binaries, toolchain modules and parts, libraries and other
     build artifacts. A new Lake binary or toolchain artifact with the same Lean Git hash
     changes the identity;
   - `build_profile_sha256`, the `qed.registry-build-profile/v1` manifest digest, binding the
     build image, adapter and recipe versions and digests, compiler and build-tool
     identities, platform, flags and
     configuration that can affect output bytes, including the dependency mount/link policy
     and declared environment inputs;
   - `dependency_edges`, the ordered direct edges as resolved for this build. Each has
     `name` (the name or path by which the build sees it), `build_key`,
     `manifest_sha256` (the exact selected immutable package manifest), `role` and
     `options` (canonical per-edge build options). Preserve edge order. Each selected
     manifest binds its own transitive edges;
   - `declared_inputs`, the ordered non-package inputs with `role`, `destination` and
     `manifest_sha256`. A source archive, generated-input recipe, external build tool or
     other input cannot enter the build without its immutable record.

   Every field is present, including empty arrays and maps; digest strings are lowercase.
   The toolchain and build-profile manifests are canonical JSON too. The build image is
   independently versioned from the checker image. A replay-only change can recheck
   existing sealed bytes without changing their original build identity. The toolchain
   manifest is the sealed inventory of the checksum-pinned release, independent of
   source package manifests and later checks. Its modules (`Init`, `Std`, `Lean`, `Lake`)
   have records pointing to that release identity and are checked like library modules.
   No implicit Mathlib dependency or ambient host tool enters an identity. A changed
   input changes its package's key and dependent keys, not unrelated packages. Do not
   reinterpret earlier `v1` keys or legacy module records.

   **Reuse scope.** The effective lookup and scheduling identity is the pair
   `(visibility_scope, build_key)` (ADR 0031, decisions 1 and 2). Missing builds queue once
   per scoped key. The initial route shares only records with established public
   redistribution and visibility entitlement for all their inputs, metadata and outputs. A private request may consume an independently public record
   without publishing its association. Future private lookup, build-key scheduling, artifact
   storage and reuse must be scoped by the entitled owner and authorization; knowledge of a
   digest confers no rights and an unentitled lookup does not reveal a hit. There is no
   cross-owner private deduplication. Private delivery is outside this decision.

2. **The result manifest.** `qed.package-version/v2` is immutable canonical JSON, named by its
   SHA-256. It holds the exact build input descriptor and key from point 1, selected dependency
   manifests and mount layout, each output's path, mode, SHA-256, size, Lake hash and role
   (`module`, a part Lean reads; `lake`: `.ilean`, `.c`, `.trace`; `js`; `source`), and
   each module's name, key, parts and import edges as the trusted module check reports them.
   The manifest names no run, date, mtime or verdict. The package run's attestation names it,
   never the reverse. Two builds of one input key may produce different manifests; both
   remain immutable evidence. For a scope and build key, use ADR 0031's recorded selection
   order (admission sequence, then manifest SHA-256). The resolved closure pins the selected
   digest; retries and adoption keep it. Revocation or rejection of the selected admission
   stops that use. A build/check-only admission may permit a sealed dependency, never a
   listing. A different selection needs a new resolution record; no silent substitution.

3. **Module records.** Each package manifest has a record for each module and its part
   digests. `qed.module-key/v2` names that module, its source-file SHA-256 (the pinned release
   record for toolchain modules), full toolchain manifest SHA-256 and precise import graph
   digest `closure_sha256`. Record identity also names the package manifest and the
   module's exact part bytes. The graph binds the root and every
   resolved module and part SHA-256 in the view being checked, import mode and each module's
   ordered edges (section 3). Canonical ordering of graph records must retain ordered
   edges and view identities. This key locates module records; the exact byte and check
   identity of section 3 decides whether a check carries over to another record. An
   unrelated package need not invalidate a module's check. A module-key hit never licenses
   skipping a package build on a different build key.

4. **Checks.** A record holds `qed-modcheck`'s result and each counted kernel's result, with
   the actual binary SHA-256, arguments, input and import-view digests, replay mode and
   part coverage, step and package run. A replay by a new binary or in a newly qualified
   mode is a package run of its own that adds evidence to the same immutable bytes.
5. **Blobs** are sealed objects under `sha256/<two hex>/<hex>` in the artifacts store, beside
   logs and exports. Trusted collection verifies each length and digest before publication
   to content-addressed storage (ADR 0030). A sealed blob is evidence of bytes, not of a
   successful mathematical check. Objects and manifests are immutable, access follows
   scope and entitlement, and delivery mounts the admitted bytes read-only (ADR 0031).
   Retain all objects referenced by evidence; eviction of local delivery caches does not
   remove them. The artifacts store gets a backup with a restore drill before any
   environment depends on it (stubbi/cloud `deploy/apps/qed/README.md:383-388`).

### 2. Which files may be recorded

The kernels and `lean -o` load a module's parts by name, from the first search-path entry that
holds a directory `<Root>` or a file `<Root>.olean` (`src/Lean/Util/Path.lean:61-65`). Under Lake,
`lean --setup` loads the part paths `setup.json` names (`Environment.lean:2231-2236`), which
happens only inside a build whose output is checked afterwards.

These are the initial public pure Lean profile's file rules. The trusted side refuses:

- a compiled Lean file or a Lean module's trace in the checkout (ADR 0005, decision 1); a tracked
  file the build changed; a source the commit lacks; a module without a source; a module root
  of the toolchain or of another package of the closure
  (ADR 0005, decision 3);
- a link other than `.lake/packages/<dependency>` to that dependency; a special file; a mode other
  than 0644 for files and 0755 for directories; a name with a newline or starting with `.wh.`; a
  file over 1 GiB; more than 500,000 files; `node_modules`, executables, native libraries, `.ltar`.

Left out: `.lake/config/<index>/`, which each workspace writes for itself and no search path holds
(`src/lake/Lake/Load/Config.lean:83-84`); `<Module>.setup.json`, written only to compile
(`Config/Module.lean:128-129`); `.hash` files, which QED writes from the manifest. ProofWidgets'
tracked JavaScript and traces (`widget/js/*.js`, `widget/js/lake.trace`,
`widget/package-lock.json.trace` at `4be2e3d5`) are a separate reviewed code generation profile
needed to migrate that pilot. It rebuilds them from source, with role `js`. Its pinned
tools, input manifests and output rules belong to the build identity. ProofWidgets embeds
them with `include_str`, so the resulting string constants reach importers and are replayed
as such. The JavaScript execution itself is outside kernel checking. Future source/codegen
and native or foreign-code profiles need explicit reviewed rules before their files are
admitted. They do not broaden the initial file rules or egress, nor make unverified code a
trusted dependency.

### 3. What a check is

1. **`qed-modcheck`** (ADR 0005, decision 5) checks each module's names and constants and, new,
   its parts: one `.olean`, or all five parts with the first marked module-system and the same
   imports in each, as Lake requires (`src/lake/Lake/Build/Module.lean:812-823`). This closes
   ADR 0005, decision 4 for supported library modules after qualification. It reports each
   module's resolved import names, modes, part choices, edge order and Lake hashes. The trusted
   side derives the import view from those reports and the exact admitted manifests, using the
   path and module-system rules of the measured toolchain. It checks this view for the parts
   actually read by the run's importer or replay mode. A report based on source headers or
   an untrusted Lake configuration does not establish that view.
2. **A kernel batch** is one process that imports once (ADR 0026) and replays each module against
   exactly the import state a process of its own would build (`Imports.state`). A batch's
   exit 0 counts only for every requested module and view whose complete replay the qualified
   binary and arguments cover; a failing batch is split until each failing module stands alone.
   The check records exact target parts, ordered resolved import view, and the replay mode.
   The initial plain-root profile must qualify replay of the relevant private part and
   import views. It does not automatically qualify exported-only, server or other module-system
   views. A check of one view cannot establish another without measured equivalence. If the
   kernel cannot replay a part/view containing declarations a run loads, a required check is
   missing. The API and listing rules reflect that absence. Environment extensions, IR and
   native execution remain outside kernel type checking.
3. **Reuse.** A kernel's result is reusable exactly when its actual binary, arguments, module
   part digests, complete ordered import view, replay mode and measured coverage match the
   required check. Bind the effective per-view profile arguments, preserving order, flags
   and mode, and normalize only transient mount paths to manifest identities. Retain the
   full actual argv and requested and checked module lists in the attestation. Batch
   grouping can share per-view checks only when the profile's measured equivalence and
   coverage establish the same effective check. The module-check result likewise binds
   its binary, arguments, target parts and resolved inputs. A source, build key, module name or aggregate package pass does not
   substitute for these bytes and checks. Every new source package build key is built from source
   in full. Keys cascade through dependency edges: 10 random changed Mathlib modules reach a
   median 66% of Mathlib, 50 reach 94% (headers' import graph, 200 draws), and any change
   reaches all 1,901 problem modules in the pilot.
4. **Stable kernel binaries.** Each verifier image builds lean4lean today, and nine verifier
   releases were pinned between 6 and 7 Dec. Use a separate versioned `qed.kernel-build/v1`
   identity: canonical JSON binds the kernel source revisions and patches, full compiler
   and toolchain manifests, dependency manifests, platform, build image, recipe, flags,
   configuration and declared build inputs. Pin the selected immutable binary SHA-256 in
   the verifier recipe for that identity, so an unrelated release reuses it. A test fails
   if a release silently substitutes a different digest under an unchanged build identity.
   Changing a compiler, dependency or flag can change that identity even with unchanged
   kernel source. Changing a build identity need not invalidate a check if the exact binary,
   arguments and coverage are unchanged. A different binary or check mode needs new checks
   of the affected held views (2.3 to 6.9 h for the pilot's Mathlib replay, #175); listings
   that require them wait. The build identity is provenance, never sufficient check evidence.

### 4. When a run lists

The worker takes a run's exact imported module views from the trusted module check and the
admitted manifests, including transitive imports, toolchain modules and the parts those
imports actually load. This module-level closure need not include every module in the
package-level closure. Each required view needs a matching module-check pass and an
acceptance by each counted kernel. A check counts only when:

- the module's actual part SHA-256s, resolved import edges, effective part selections and
  `closure_sha256` match those required by the run;
- the actual binary's SHA-256 and normalized arguments equal those in the listing run's verifier
  release, and its qualified mode and replay coverage encompass the required view.
  Profiles name kernels, not hashes (`crates/qed-verify/src/env.rs:38-70`), so the worker
  takes the hashes from the tool table of the image digest each Job ran, recorded when the
  Job was created (ADR 0030), never from a pod. A check by a changed binary or for an
  unqualified mode no longer counts for new listings that require it;
- its package run is sealed under a signed head, with evidence for the check. A batch
  result recorded earlier counts from then.

The standard verification still runs: QED builds and seals the run's own outputs, exports
the environment, checks its own modules through its counted kernels, compares pairs where
required and checks axioms. A package manifest, delivery admission or dependency check by
itself cannot give a run a verdict. The run's attestation records the exact package
manifests and package runs behind the required checks, including kernel and mode. A module
that a kernel rejected stays in the sealed package (ADR 0031); a run whose required import
view includes that rejection, a missing check or unsupported replay coverage lists nothing,
and its record says why. No listing in a registry environment rests on a duplicate theorem
a counted kernel skipped (#176, below).

### 5. One writer per run

A package run has one driving worker at a time, because two drivers could let the kernels check
bytes Y while the records accept the sealed bytes X. These must each have one writer: the run's
step state, its seal (the hash list the records rest on), batch results, the records, and the tree
on the run's volume after the seal. Every database write of a library run carries the run's fencing
token and fails with an older one. Writes outside the database, Jobs and uploads, are fenced as
ADR 0030 decides. A verified content-addressed write can only preserve the bytes at its immutable
key. It cannot change their scope, check state, entitlement or manifest selection.

### 6. The trust boundary

The trusted side reads more than `docs/verification.md` (lines 18 to 25) allows today: the hash
lists of `seal:hash` and `admit` (ADR 0030, 0031), and the imports and Lake hashes `qed-modcheck`
reports. Each comes from a pod that runs only QED's code on read-only files, is bounded, and is read
in pages. The pull requests that add them amend that section.

### 7. Why this is sound

A package's build writes its own tree only. The trusted module check binds the module's names,
constants, parts and import graph to the immutable admitted bytes. Each counted kernel replays
the required declaration view on top of the same imported parts in the same order as Lean.
By induction over that graph, the declarations within the qualified replay coverage of a
listing were checked by each counted kernel, subject to the boundaries below. Section 4
refuses a listing outside that coverage and ties every required view to the bytes the run
loads. The builder establishes the link from source and declared build inputs to those bytes
(ADR 0023). A sandboxed build does not establish kernel validity. ADR 0008, section 5 kept
builds off the Lean pool so modules came from a signed build; the checked registry can replace
that path when the evidence and coverage gates pass.

### 8. The old path ends

- **ADR 0019's builds** end once a registry environment replaces `v4.33.1-fc-9097e2f9`, after its
  last image is compared byte for byte with the registry's files; ADR 0008 and 0019 are amended.
- **ADR 0020, #152** stays a benchmark-only departure; nothing in the registry comes from it.
- **#158** is implemented by ADR 0048 as a bridge: it replays the one pinned legacy signed
  library image root by root and lists on that record. Step 44 of #175 supersedes its listing
  rule with records keyed by content and named per kernel in each attestation, and step 61
  replaces the image.

## What a run takes as given

Amends ADR 0021's section of that name once runs list from records. A listing in a registry
environment says what every counted kernel checked in the run's required declaration views.
It does not extend those checks to unused views or parts. Constants marked unsafe or partial
are outside the checks because `Lean.Replay` skips them (v4.33.1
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
- **Exported parts.** Whether the counted kernels can replay the exported parts and import views
  that module-system projects load; until the relevant mode is qualified the API records the
  missing coverage, and a run needing it cannot list.
- **Other build profiles.** Which source, code generation, native and foreign-code profiles can
  be qualified with declared immutable inputs and isolated builds; no generic execution support
  is claimed until those constraints and exact coverage have been verified.
- **lean4lean and module-system duplicates.** lean4lean rejects a legitimate module-system
  duplicate (`alreadyDeclared`). The pilot's first replay counts how many modules that rejects.

## Consequences

- Library runs list only after #176's check, qualified replay coverage, matching sealed
  checks and public entitlement. ADR 0005, decision 2 holds without a departure once
  the source-built image is withdrawn. Counts on the site come from these records.
- A distinct binary, argument set, import view or required coverage may require new checks of
  held bytes. An unchanged check identity keeps its evidence across verifier releases.
- Initial public pure Lean package support is a measured subset of the arbitrary dependency
  goal. Neither package identity, check semantics nor delivery depends on Mathlib.
