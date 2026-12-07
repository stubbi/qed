# 0028: The registry is the library

Status: proposed, 7 Dec 2026. Builds on ADR 0005, 0008, 0019, 0021, 0023 (#168), 0024 (#169), 0025
(#171), 0026 (one import per kernel step, #174) and 0027 (#173). The order of work, with
its estimates, is #175; it replaces item 6 of ADR 0025's order (#158).

## Context

- **Library images.** A manual workflow builds each library environment from a reviewed recipe on
  a hosted runner (ADR 0019; 4 h 47 min for `v4.33.1-fc-9097e2f9`, #154); draft #152 (ADR 0020)
  takes Mathlib's published build cache for a benchmark. Steps and the worker mount the image, and
  runs take its modules as given, so nothing they declare is listed (ADR 0021, decision 3).
- **Module records.** #168 records challenge modules under `qed.module-key/v1`: one file,
  `out.olean`, and at most 64 imports (`crates/qed-core/src/module.rs:17-24` on its branch).
- **The library.** At the pins of `v4.33.1-fc-9097e2f9` the headers name 8,312 Mathlib modules and
  2,187 Formal Conjectures modules. All Mathlib modules and the 1,901 problem modules use the
  module system, so Lean writes each in parts (decision 1, point 9); every problem module imports
  `Mathlib`.
- **Measured** on 7 Dec 2026: a one-module `build:challenge` took a median of 59 s (18 to 23 s
  outside gVisor, #163), each counted kernel about 40 s per module (3 s natively, ADR 0022). A build
  step spends 25 to 30 s importing the 5 GB closure; a later process in one sandbox is no faster.
- **Lake**'s artifact cache at v4.33.1 and v4.36.0 uses a 64-bit hash
  (`src/lake/Lake/Build/Trace.lean:100-101`) that its help calls not cryptographically secure
  (`src/lake/Lake/CLI/Help.lean:481`).

## Decision

QED builds, checks and records every library module it uses; its runs take compiled modules only
from those records, and people and agents outside get the same files with their evidence.

### 1. QED builds and checks every package version

1. **A package version** is a package at one commit, built with one toolchain against one version of
   each dependency. Its build key is the SHA-256 of the RFC 8785 JSON of `qed.package-build/v1`,
   package, repository, commit, `lean_sha256` and each dependency's manifest SHA-256; a key with a
   manifest is not built again. The toolchain's modules (`Init`, `Std`, `Lean`, `Lake`) are a
   package version too, taken from the checksum-pinned release and checked like the rest.
2. **Library runs are a job kind of their own**, `library`, in the namespace `qed-library`, with
   their own quota, PriorityClass and room accounting. #167's room loop then counts `verify` jobs
   only (at 68fc375, `claim_within`, `note_room`, `end_held_waits` and `current_hold` in
   `crates/qed-core/src/db/jobs.rs` count every running `verify` job). A run of subject kind
   `package` stays on one node with one volume (ADR 0024, decision 5).
3. **Its steps**, each a Job on the Lean pool unless marked trusted:
   - `fetch:source` clones the commit, with egress to its Git host only, and outputs the SHA-256 of
     every tracked file.
   - `fetch-js` then `build:js`, for ProofWidgets, under a step label and network policy of their
     own: a checksum-pinned Node.js and the lockfile's npm packages by integrity, from `nodejs.org`
     and `registry.npmjs.org` only; then the build, offline, lifecycle scripts off (ADR 0019).
   - `stage:dependencies`: `collect` Jobs copy each dependency's recorded files, checked by SHA-256,
     and write each output's `.hash` from the manifest; Lake writes a missing one for every output
     it reads (`Build/Module.lean:877-893`, `Build/Common.lean:401-409`).
   - `build:package`: `lake --no-cache build`, offline, only the package's tree writable. At the step
     limit the next one resumes on the same volume; the last must pass `lake --no-build build`.
   - `seal:hash` runs only QED's code on the read-only tree and outputs each file's path, mode, size
     and SHA-256. The trusted side applies the file rules (point 4). From here on no step mounts the
     tree writable, so every later step reads the sealed bytes.
   - `seal:upload`: for each SHA-256 the bucket lacks, the worker issues a pre-signed PUT to a key
     under the run's staging prefix, expiring with the Job, at most 1,000 to an idempotent Job, each
     with `x-amz-checksum-sha256`. Unless the bucket refuses a mismatched body, a `check:uploads` Job
     with read URLs only hashes each object. Then the worker copies each into `sha256/` server-side.
   - `check:modules` runs `qed-modcheck` (ADR 0005, decision 5) with the parts check (point 9) and
     outputs each module's imports and Lake hashes. The trusted side computes the keys and writes
     the manifest (decision 2); a dependent package's run may start from here.
   - `kernel:<counted kernel>` in batches in import order, each one process that imports once
     (ADR 0026) and replays each module against exactly the import state a process of its own would
     build. A batch's modules count as accepted only when it exits 0; a failing batch is split until
     each failing module stands alone. Each batch's result is recorded when it ends.
   - `record` (trusted) writes one module record per module with its checks.
4. **File rules.** The kernels and `lean -o` load module parts by module name, from the first
   search-path entry that holds the root's directory (`src/Lean/Util/Path.lean:61-65`); under Lake,
   `lean --setup` loads the part paths that `setup.json` names (`Environment.lean:2231-2236`), which
   happens only inside a build whose output is replayed. No other file changes what is loaded.
   - Refused: a compiled Lean file or a Lean module's trace in the checkout (ADR 0005, decision 1);
     a tracked file that changed, the JavaScript below aside; a source the commit lacks; a module
     without a source; a module root of the toolchain or of another package of the closure (ADR 0005,
     decision 3); a link other than `.lake/packages/<dependency>` to that dependency; a special
     file; a mode other than 0644 for files and 0755 for directories; a name with a newline or
     starting with `.wh.`; a file over 1 GiB; more than 500,000 files; `node_modules`,
     executables, native libraries and `.ltar` files.
   - Left out: `.lake/config/<index>/`, which each workspace writes for itself and no `LEAN_PATH`
     holds (`Load/Config.lean:83-84`); `<Module>.setup.json`, written only to compile
     (`Config/Module.lean:128-129`); `.hash` files, which QED writes from the manifest.
   - ProofWidgets' tracked JavaScript and its traces (`widget/js/*.js`, `widget/js/lake.trace`,
     `widget/package-lock.json.trace` at `4be2e3d5`) are removed before `build:js` rebuilds them,
     as role `js`. ProofWidgets embeds them with `include_str` (`HtmlDisplay.lean:16` at v0.0.108),
     so the strings become constants, which the kernels replay like any other.
5. **Bounds.** A `build:package` that reaches the step limit without finishing a module faults the
   run: Lake writes a module's trace only when it completes (`Build/Common.lean:325`) and clears its
   outputs before compiling (`Build/Module.lean:976`), so that module would restart forever. Each
   package version has a cap of build hours, set from its last measured build. After each
   `build:package` the tree is checkpointed under the staging prefix, which expires; a checkpoint
   never enters `sha256/`, and nothing trusts it.
6. **The worker never holds a package.** Today the executor copies each writable mount back to the
   worker (`crates/qed-worker/src/kube/mod.rs:517-565` at 68fc375), at most 4 GiB into a 20 GiB
   emptyDir (stubbi/cloud `worker.yaml:174-178`). A library step's outputs stay on the run's volume
   and reach the bucket only through `seal:upload` Jobs on the Lean pool. Every list the worker
   takes from a library step (hashes, imports, batch results) is streamed into the database in pages
   of at most 10,000 entries, so none has to fit in its memory.
7. **Restarts, with one driver.** Today a stopping or lost worker ends or retries its runs (#167 at
   68fc375: `release_held`, `jobs.rs:640`; `release_expired`, `:363`).
   - A library run's step, volume claim, uploads and finished batches live in the database. A
     stopping worker leaves its Jobs and labelled volume in place; the next adopts the run at its
     step. A fencing token, raised at each adoption and checked by every write the run makes, keeps
     one worker driving it. A run adopted three times after its worker ended uncleanly faults.
   - Library jobs are leased only by a worker of their own, `qed-worker-library`, with its own
     memory limit; the user worker leases `verify` jobs only, so a library run that ends its worker
     expires no user lease and costs no user job an attempt.
   - A pod ended by `PreemptionByScheduler` (Kubernetes v1.36.0 `core/v1/types.go:3534`, `:3573`)
     or waiting for room starts again as a new Job on the same volume. #167's abandonment, reaper,
     ten-minute rule and bound on refused time do not apply to library runs.
   - A volume lost before `seal:hash` resumes from the checkpoint. One lost after it is restaged
     from `sha256/`, each file checked by SHA-256, or the run returns to `seal:hash` and drops every
     result tied to the earlier seal.
8. **Low priority, enforced.** A PriorityClass's value and `preemptionPolicy` cannot change
   (v1.36.0 `pkg/apis/scheduling/validation/validation.go:66-67`), so two classes are added:
   `qed-library` at -5, `Never`, above the autoscaler's cutoff of -10, and `qed-step` at -1,
   `PreemptLowerPriority`, for user steps and their `collect` Jobs; `qed-verify` stays for the warm
   DaemonSets. A quota scoped by PriorityClass matches pods only (`core/v1/types.go:7813-7814`),
   hence the namespace. Every library Job, restarts included, starts only while no user job is
   queued and the users' p95 pod wait over the last hour, from ADR 0025 decision 1's timings, is
   under 10 s, a threshold this ADR sets; so a user step waits at most for one preemption and its
   grace period. User queue alerts and the SLO count `verify` jobs only; `QedLibraryStuck` fires at
   48 h or two package faults in a day, and first checks whether users held all four Lean nodes.
   This weakens the guarantees on QED's holds and on the step Jobs' class (stubbi/cloud
   `docs/guarantees.md`, lines 48 and 53).
9. **Parts.** Lean writes a module-system file as `.olean`, `.olean.server`, `.olean.private`,
   `.ir.sig` and `.ir` (v4.33.1 `src/Lean/Environment.lean:1901-1915`). A root without the module
   system, as every QED run module is, imports the private and IR parts (`:2093-2125`, `:2190`), and
   `leanchecker` replays the private part (`src/LeanChecker.lean:30-33`). A record covers every
   part. The parts check accepts one `.olean`, or all five parts with the first marked as
   module-system and the same imports in each; Lake counts a module-system module built only with
   all five (`src/lake/Lake/Build/Module.lean:812-823`). No kernel checks the IR parts. This closes
   ADR 0005, decision 4 for library modules.
10. **One sandbox per package.** One step per module and one build per package both pay the import
   in every Lean process, since Lake starts one per module; steps per module add up to three Jobs of
   4 to 7 s each (ADR 0024), about 52 h over the 10,499 modules (#175 has the inputs).
11. **Soundness.** A package's build writes its own tree only; `qed-modcheck` checks each module's
   names, constants and parts, and each counted kernel replays its private part on top of its
   imports as Lean's import reads them. By induction over the import graph, each constant a QED run
   loads was checked by every counted kernel, within "What a run takes as given"; records and
   admission tie those bytes to the bytes runs load. The build decides only the link from source to
   module (ADR 0023). ADR 0008, section 5 wanted modules from a signed build; with every module
   replayed, the builder is trusted for that link only.

### 2. A package version in the registry

1. **The manifest** (`qed.package-version/v1`, RFC 8785 JSON, named by its SHA-256) holds the
   build's inputs and outputs only: package, repository, commit, toolchain, `lean_sha256`, build key,
   dependency manifests, mount path; each file's path, mode, SHA-256, size, Lake hash and role
   (`module`, a part Lean reads; `lake`: `.ilean`, `.c`, `.trace`; `js`; `source`); each module's
   name, key, parts and imports as `check:modules` reported them. It names no run, date, mtime or
   verdict; the package run's attestation names it.
2. **Module records** gain one record per package version and module, with its parts and the key
   `qed.module-key/v2`: #168's fields with `environment` the toolchain's core environment,
   `environment_image` empty, and `imports` replaced by `closure_sha256`, the SHA-256 of the sorted
   list of every module of its closure with each part's SHA-256. Two builds of one key may differ in
   bytes; both are kept. A record holds `qed-modcheck`'s result and binary SHA-256, and per counted
   kernel the result, binary SHA-256, batch step and attestation.
3. **Blobs** live in the artifacts bucket under `sha256/<two hex>/<hex>`, beside every log and
   export. Nothing removes them, so nothing enters unchecked. The bucket becomes the only source of
   library bytes and gets a backup and a restore drill before an environment depends on it
   (stubbi/cloud `deploy/apps/qed/README.md:383-388`).
4. **Evidence.** The package run's attestation, logged under a signed head, states the inputs, the
   sandboxes, the manifest built, and per binary which modules `qed-modcheck` passed and each
   counted kernel accepted, rejected or did not reach. A replay by a new binary is a run of its own.
5. **Reuse.** A kernel's result on a module is a function of its binary, the module's bytes and its
   closure's bytes, given the import state of decision 1, point 3; `qed-modcheck`'s, of its binary
   and the module's bytes. A check is reused exactly when these match and the binary is the current
   release's. Builds are not reused. Keys cascade: the median Mathlib module has 33 transitive
   dependents; 10 random changed modules reach a median 66% of Mathlib and 50 reach 94% (headers'
   import graph, 200 draws), and any change reaches all 1,901 problem modules. A Mathlib bump
   replays most of Mathlib and all of Formal Conjectures; whole package versions carry over.

### 3. Steps get modules from images assembled from records

Pod Security `restricted` allows `image` volumes and refuses `hostPath` (v1.36.0
`check_restrictedVolumes.go:94-109`); copying the closure into each run costs 5 GB of network.

1. **Assembly.** The `Library images` workflow stops building. Given manifest SHA-256s, it checks
   that a sealed attestation under a signed head names each, downloads and checks each file by its
   SHA-256, writes deterministic layers (sorted paths, the manifest's modes, fixed owners and
   mtimes, a pinned compressor) with the `.hash` files, and pushes, signs and attests the image with
   the manifests' SHA-256s as annotations. It runs no package code.
2. **Admission, once per digest.** An `admit` Job runs only QED's code on the image, mounted
   read-only, and outputs each file's path, mode, size and SHA-256. The worker compares the list
   with its manifests (no extra, missing, linked or special file; each SHA-256 equal; no module root
   in two packages) and records the result per digest and verifier release. The worker mounts no
   library image and learns environments from manifests; a step only mounts the digest.
3. **`LEAN_PATH`** is the toolchain's library, the library's directories in dependency order, then
   the run's own. Lake decides up to date by hash and reads mtimes only with `--old`
   (`Build/Common.lean:213-223`). `environment_image` in #168's key and ADR 0025's run key becomes
   the SHA-256 of the closure's manifests.
4. **Listing.** The worker takes a run's closure from the imports `check:modules` reported for the
   run's modules and for every library module, never from headers a build wrote. For each module of
   it, toolchain modules included, it needs a `qed-modcheck` pass and an acceptance by each counted
   kernel, and a check counts only when:
   - its module's part SHA-256s and `closure_sha256` equal those in the run's admitted manifests,
     since two builds of one key may differ in bytes;
   - its binary's SHA-256 is the one the run's profile names; for a Job a worker adopted, that is the
     binary in the Job's own verifier image digest;
   - its package run's attestation is sealed under a signed head; a batch result recorded earlier
     counts from then on.

   The attestation names the package runs behind those checks, per kernel, and the run lists when
   they cover its closure. A module a kernel rejected stays in the image, keeping its package whole
   for Lake; a run whose closure holds it lists nothing, and its record says why.

### 4. Access from outside

- **API and MCP.** `GET /api/v1/packages/{name}` lists the versions QED built and their checks;
  `.../{manifest}` gives the manifest, with `?format=sha256sum` for a build directory (no `.trace`)
  or for Lake's cache; `.../closure` gives every dependency's manifest; `.../lake-mappings`, Lake's
  mappings. `GET /api/v2/artifacts/{sha256}` (ADR 0025, decision 6) answers for a public object with
  a short-lived pre-signed GET of that object alone. Images are public and signed.
- **Lake.** QED serves mappings and artifacts as a service of `kind = "s3"`
  (`Config/LakeConfig.lean`). Lake checks a download against its 64-bit hash only
  (`Config/Cache.lean:553-559`), unpacks an `.ltar` a mapping names (`Build/Module.lean:742-747`),
  and runs library code once it elaborates. QED's mappings come from the manifest, with no `.ltar`;
  their input hashes come from unchecked traces. So, for each package of the closure, the user
  downloads everything at once (`lake cache get <mappings> --scope`, v4.33.1
  `CLI/Main.lean:477-499`; `--package` on v4.36.0), checks every SHA-256, adds the mappings without a
  service, restores with `lake build --no-build`, which fails instead of compiling
  (`Build/Common.lean:314-318`), and checks the restored build directories by path, before anything
  elaborates. Lake writes its own trace on restore (`Build/Module.lean:1032`).
- **Without the cache** Lake needs each module's `.trace` and outputs (`Build/Module.lean:1068-1078`
  with `:812-823`): the `.olean` and IR parts, `.ilean`, `.c`, and a `.hash` beside each.
- **Checking.** The manifest's SHA-256 is in an attestation under a signed head; each file passes
  `sha256sum -c`; each record names the steps that checked it, which can be run again. `.c`,
  `.ilean`, traces and `js` files are served as built, and say so.

### 5. The old path ends

- **ADR 0019's builds** end once a registry environment replaces `v4.33.1-fc-9097e2f9`, after its
  last image is compared byte for byte with the registry's files. Its pins stay in
  `deploy/environments/<id>/`; its fetch and build rules move into the package run. ADR 0008,
  sections 2, 3 and 5, and ADR 0019 are amended then.
- **ADR 0020, #152** stays a benchmark-only departure; nothing in the registry comes from it.
- **#158** is superseded by records keyed by content and named per kernel in each run's attestation.

## What a run takes as given

Amends ADR 0021's section of that name once runs list from records. A listing in a registry
environment means each constant of the run's closure had its type and value checked by every
counted kernel, except constants marked unsafe or partial, which the replay skips (v4.33.1
`src/Lean/Replay.lean:179-181`). Until #176 is fixed, a theorem matching one in its imports by name,
type and universes is skipped too (`Replay.lean:90-96`), while import may keep the later copy
(`Environment.lean:2340-2341`); no library declaration is listed before that fix. Still taken as
given: extension entries and IR; Lean's reader of compiled files, which does not validate them
(ADR 0005, Consequences), so a crafted file controls the process that reads it, and it now reads
files any package build wrote; the kernels and `qed-modcheck`, by SHA-256; the link from source to
bytes; the toolchain release's files as bytes.

The trusted side also reads, beyond `docs/verification.md` (lines 18 to 25), the hash lists of
`seal:hash` and `admit` and the imports and Lake hashes `qed-modcheck` reports, each from a pod that
runs only QED's code and streamed in pages; the pull requests that add them amend that section.

## Open questions

- **Layout.** One image per package version, or one per environment with every package's modules
  in one tree and one layer per package version. Each `LEAN_PATH` entry costs failed probes for the
  modules after it: `import Mathlib` makes 269,316 (#173). ADR 0029 measures `import Mathlib` under
  gVisor with production flags both ways, and says how Lake projects see packages in a merged tree.
- **Same bytes.** Whether Lean writes the same bytes for the same inputs, which decides whether
  checks carry over; the first Mathlib build compares its files with ADR 0019's image.
- **Bucket checksums.** Whether Hetzner refuses a body that fails `x-amz-checksum-sha256`.
- **Lake input hashes.** Whether Lake computes the same ones at another path.
- **Import cost.** Whether imports under gVisor are CPU time, which sets a build's length.
- **Exported parts.** Whether the counted kernels can replay the exported parts that module-system
  projects outside QED load; until then the API says no kernel checked them.
- **lean4lean.** Whether its replay skips the same constants as `Lean.Replay`, read at 61ff34d.
- **Scale.** Past one image pull request per digest and 480 GB of node disk (about 30 Mathlib
  versions), a node-local store behind a CSI plugin would replace images, by its own ADR.

## Consequences

- Library runs list, and once the source-built image is withdrawn ADR 0005, decision 2 holds.
- Package files never pass through the app nodes; the workers read paged lists, manifests and
  about 12,700 records a version. Only QED's library pods can be preempted.
- stubbi/cloud gains a namespace, a library worker, two PriorityClasses, step labels, alerts, a
  bucket backup, two weaker guarantees, and one image pull request per digest. A change to a
  counted kernel replays every held version before its listings resume.
