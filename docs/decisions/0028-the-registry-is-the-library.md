# 0028: The registry is the library

Status: proposed, 7 Dec 2026. Builds on ADR 0005, 0008, 0019, 0021, 0023 (#168), 0024 (#169), 0025
(#171), 0026 (one import per kernel step) and 0027 (imports under gVisor); the last two are being
written. Replaces item 6 of ADR 0025's order of work (#158) and moves two of its items earlier (Order
of work). Each step below amends the ADRs it names when it merges.

## Context

**Library images.** A library environment is an OCI image built from a reviewed recipe
(`deploy/environments/v4.33.1-fc-9097e2f9/`) by the manual `Library images` workflow on a hosted
4-vCPU runner (`.github/workflows/library-images.yaml:27-28`, ADR 0019). Its first source build took
4 h 47 min of the job's 350 minutes (#154). Draft #152 (ADR 0020) takes Mathlib's published build
cache for one benchmark environment, a departure from ADR 0005, decision 2. Every step pod mounts the
image read-only as an image volume, and `qed-library-warm` pulls it onto each Lean node
(stubbi/cloud `deploy/apps/qed/warm.yaml:61-117`).

**Trust.** Runs take the library's compiled modules as given, so their declarations are `unchecked`
and are not listed (ADR 0021, decision 3; `listing::took_library_as_given`,
`crates/qed-core/src/listing.rs:86`). #158 plans one environment replay per image, split by root.

**Module records.** #168 (ADR 0023) records challenge modules under `qed.module-key/v1`
(`crates/qed-core/src/module.rs:17`) and serves them (`crates/qed-web/src/modules.rs`). A record
holds one file, `out.olean`, of at most 64 MiB, and a key names at most 64 imports
(`module.rs:21-24`).

**What the library is.** At the pins of `v4.33.1-fc-9097e2f9` the import headers name 8,312 Mathlib
modules and 2,187 Formal Conjectures modules. Every Mathlib module and all 1,901 problem modules
start with `module`, and every problem module imports `Mathlib`. Lean writes a module-system file in
parts: `.olean`, `.olean.server`, `.olean.private`, then `.ir.sig` and `.ir` (v4.33.1
`src/Lean/Environment.lean:1901-1915`). A root without the module system, as every QED run module
is, imports the private part of each module (`importModulesCore`, `Environment.lean:2107-2125`),
which is the part `leanchecker` replays (`src/LeanChecker.lean:30-33`).

**Measured in production**, 7 Dec 2026: 12 sealed pairs in `v4.33.1-fc-9097e2f9`, verifier
`main-20261207183635-2125eba` (after #164).

| Step | Production | Outside gVisor |
| --- | --- | --- |
| `build:challenge`, one module (42 steps) | median 59 s, p25 53 s, p75 63 s | 18 to 23 s (#163) |
| `kernel:lean-4.33.1`, per module (11 steps of 2 to 7 modules) | median 39 s | 3.1 s (ADR 0022) |
| `kernel:lean4lean-4.33.1`, per module | median 40 s | 3.2 s (ADR 0022) |
| A whole pair | 14 to 26 min | |

About 25 to 30 s of a build step is the import of the Formal Conjectures closure, about 5 GB of
compiled modules, under gVisor. A kernel step runs its modules one after another in one pod; steps
of 2 to 7 modules average 18 to 53 s a module, with no fall as the count grows, so a later process
in the same sandbox imports no faster. Lean loads every module of an import closure into each
process; it cannot import part of one.

**Lake.** v4.33.1 and v4.36.0 both have a remote artifact cache (`lake cache`, decision 4). Its hash
is 64 bits (`src/lake/Lake/Build/Trace.lean:100-101`), and its help says it uses no
cryptographically secure hash (`src/lake/Lake/CLI/Help.lean:481`).

## Decision

QED builds every library module it uses, checks each with its counted kernels, and records it. Its
runs take compiled modules only from those records. People and agents outside get the same files
and the evidence for each.

### 1. QED builds and checks every package version

1. **A package version** is a package at one commit, built with one toolchain against one version of
   each dependency. Its build key is the SHA-256 of the RFC 8785 JSON of the schema
   (`qed.package-build/v1`), the package, repository and commit, `lean_sha256`, and the manifest
   SHA-256 of each dependency (decision 2). A package version whose build key has a manifest is not
   built again. The worker plans a closure from a recipe's pins (`pins.tsv`), dependencies first:
   Batteries, Qq and the other small packages, Aesop, Plausible and ProofWidgets, Mathlib, Formal
   Conjectures.
2. **Its run** is a verification of subject kind `package`, with these steps:
   - `fetch:source`: clones the commit with egress to the package's Git host and checks it. A
     package that builds JavaScript (ProofWidgets) prefetches its integrity-pinned npm packages
     here, with lifecycle scripts off, as ADR 0019 does. The checkout must hold no compiled file
     (ADR 0005, decision 1).
   - `stage:dependencies`: `collect` Jobs copy each dependency's files from the blob store onto the
     run's volume, each checked against its SHA-256 as it is written. Once per package build.
   - `build:package`: `lake --no-cache build` with no network, the dependencies mounted read-only
     at the paths their images use (decision 3), and only the package's own tree writable. A build
     that reaches the step limit stops Lake, and the next `build:package` step resumes in a new
     sandbox; Lake rebuilds only what it has not finished. The last one must pass
     `lake --no-build build`.
   - `seal:package` (trusted): lists the tree without following links, refuses links, special
     files, a module root another package of the closure has, and a module whose parts are not one
     module's (point 5); hashes every file; writes the manifest; uploads the files.
   - `check:modules`, then `kernel:<counted kernel>` for each counted kernel: batches of modules in
     import order, each batch sized to end within the step limit and run as one process that imports
     once (ADR 0026). A module is skipped when a record already holds an acceptance by the same
     kernel of the same module bytes over the same closure bytes (decision 2, point 5).
   - `record` (trusted): writes one module record per module with what each kernel did.
3. **One sandbox per package.** Steps of one module each and one build per package both pay the
   import in every Lean process, since Lake starts one per module. Steps per module add the pods and copies of each step: up to
   three Jobs at 4 to 7 s each (ADR 0024), about 18 s a module. Taking the import as proportional to
   the closure (30 s for the 5 GB closure; a Mathlib module's closure is on average 13% of it, by
   source size), the 10,499 modules cost:

   | | Compiling | Imports under gVisor | Pods and copies | Total |
   | --- | --- | --- | --- | --- |
   | One step per module | 19 h | 27 h | 52 h | about 98 step-hours, 8 at a time |
   | One build per package | 19 h | 27 h | none | about 46 h, Lake schedules it |
   | Same, after ADR 0027 | 19 h | a few h | none | about 22 h |

   Compiling is the 4 h 47 min hosted build on 4 vCPU. A model that weighs each module by its source
   size and schedules the import graph gives 0.6 h for its longest chain of imports, and 3.3 h
   (Mathlib) on 5 parallel Lean processes. These are runner-hours; the first in-cluster build
   measures cpx52 hours, and ADR 0025 decision 1 measures whether the import is CPU time.
4. **Why one sandbox per package is sound.** The build runs code of the package and its dependencies
   with write access to the package's own tree. It cannot write another package's files: those are
   mounted read-only, and each package version has its own sandbox. Afterwards `qed-modcheck`
   checks every module's names and constants (ADR 0005, decision 5), and each counted kernel replays
   every module's private part on top of its imports, which Lean's import reads from the recorded
   bytes. By induction over the import graph, every constant a QED run loads was checked by every
   counted kernel, whoever wrote the file. Content addressing ties the bytes the kernels
   replayed to the bytes a run loads: the manifest names each file's SHA-256, and admission checks
   each image against it (decision 3). What the build decides is the link from source to module, as
   in ADR 0023's threat model: a package's code, or a dependency's tactic, can make a module compile
   to other well-typed declarations. The page shows the declarations the module holds, from QED's
   export of it. ADR 0008, section 5 kept builds off the Lean pool so that modules came from a signed
   build. With every module replayed, the bytes no longer have to come from a trusted builder.
5. **Parts.** A record covers every part Lean wrote. `qed-modcheck` gains a parts check: a module is
   one `.olean`, or all of `.olean`, `.olean.server` and `.olean.private`, whose first part says it
   is a module-system file and whose parts name the same imports; anything else fails the step. This
   closes ADR 0005, decision 4 for library modules. A module-system project outside QED loads the
   exported parts, which no counted kernel replays: the API says so until a replay of them exists.
6. **Low priority, enforced.** In stubbi/cloud:
   - A namespace `qed-library` for library Jobs, with its own ResourceQuota, LimitRange, Role for the
     worker, default-deny policies and the `qed-verify-sandboxed` rules. A quota scoped by
     PriorityClass matches pods only (`ResourceQuotaScopePriorityClass`, Kubernetes v1.36.0
     `core/v1/types.go:7813-7814`), so in `qed-verify` library Jobs and volumes would count against
     the users' `count/jobs.batch` and `persistentvolumeclaims`.
   - A PriorityClass `qed-library` at -5: below `qed-verify` (-1), above the autoscaler's cutoff of
     -10, so it may start Lean nodes up to `qed_lean_max_nodes` (4); `preemptionPolicy: Never`.
   - `qed-verify` gets `preemptionPolicy: PreemptLowerPriority`. On the tainted pool only QED pods
     run, and the warm DaemonSets share its priority, so only library pods can be preempted. They
     have a grace period of 5 s; Lake resumes a preempted build, and a kernel batch records nothing
     until it ends.
   - The worker leases library jobs in a class of their own (`QED_CLASSES` `B`) only while no user
     job waits.
   - The gate: with ADR 0025 decision 1's step timings, the p95 time until a user step's pod runs
     stays within 10 s of the week before while a library builds. Otherwise `B=0` stops library work.
7. **Capacity.** A library build pod requests 20 GiB and 8 CPU, one to a cpx52 (22.3 GiB), and runs
   4 to 6 Lean processes, as memory allows. On an idle pool of 4 nodes, from the table above: Mathlib
   in one pod, 4 to 5 h (3 h after ADR 0027); Formal Conjectures, 1 to 4 h, in shards on several
   nodes once Mathlib's image is admitted, as #154 does; replay of 10,499 modules by two kernels at
   1 to 3 s each with ADR 0026, about 1 h on 4 pods. Without ADR 0026 every replayed module pays its
   import again, about 80 h. About 6 to 10 h a version in total, longer under user load.

### 2. A package version in the registry

1. **The manifest** (`qed.package-version/v1`, RFC 8785 JSON, identified by its SHA-256) states what
   the build made: package, repository, commit, toolchain and `lean_sha256`, build key, each
   dependency's manifest SHA-256, the path the package is built and mounted at
   (`/opt/lib/<package>/<build key prefix>`), the build's verification and attestation, and every
   file of the tree with its path, SHA-256, size, mtime as Lake left it, Lake's hash, and its role:
   `module` (a part of a module), `lake` (`.ilean`, `.c`, `.ir`, `.trace`, `.hash`: Lake's files,
   checked by no kernel), or `source`. For each module: its name, key, direct imports as
   `qed-modcheck` read them, and its parts. Mathlib's manifest is a few MB. It holds no verdict.
2. **Module records** (`module_records`, extended additively) gain a record per package version and
   module, with its parts, and the key `qed.module-key/v2`: #168's fields with `environment` the
   toolchain's core environment, `environment_image` empty, and `imports` replaced by
   `closure_sha256`, the SHA-256 of the sorted list of every module of its import closure with the
   SHA-256 of each part. A key is an index: two builds of one key may differ in bytes, and both are
   kept. A record's status follows ADR 0023 and is per counted kernel: the kernel, its tool SHA-256,
   the replay step and its attestation.
3. **Blobs** go into the artifacts bucket under `sha256/<two hex>/<hex>`, as every blob does
   (`crates/qed-core/src/blob.rs:18-19` on #168), so a file two versions share is stored once.
   Nothing removes them. A Mathlib and Formal Conjectures version is about 10 GB, estimated from
   Mathlib's 6.5 GB build (docs/engine-status.md).
4. **Evidence.** The package run's attestation is sealed and logged like any run, so the manifest's
   SHA-256 is under a signed head (ADR 0015) anchored in Rekor. It states: this package at this
   commit, with this toolchain and these dependency manifests, was built in these sandboxes and
   produced the files of this manifest; `qed-modcheck` accepted these modules; each counted kernel,
   with this binary, accepted these modules and rejected or did not reach these. A later replay, by
   a new kernel binary, is a run of its own that adds acceptances to the same records.
5. **Upgrades.** A kernel's verdict on a module is a function of the kernel binary, the module's
   bytes and its closure's bytes, so an acceptance is reused exactly when all three match. The
   build is not reused: every package version builds from source. Keys cascade, since a key names
   the whole closure. In the import graph of the pins (a lower bound: headers only), a Mathlib module
   has a median of 1,927 modules downstream. Ten changed Mathlib modules change the closure of a
   median 72% of all 10,499 modules, fifty change 95%, and any change reaches every problem module.
   So a Mathlib bump rebuilds and replays most of Mathlib and all of Formal Conjectures. What carries
   over is whole package versions: a bump that keeps Batteries, Aesop, Qq, ProofWidgets and
   Plausible at their pins builds none of them, and a Formal Conjectures commit on the same Mathlib
   builds Formal Conjectures only. Replays carry over only if Lean writes the same bytes for the same
   inputs; step 15 measures that.

### 3. Steps get modules from images assembled from records

| Way | Fits `restricted`, gVisor, the step limit | Disk and dedupe | Now |
| --- | --- | --- | --- |
| An image per package version, assembled from records | `image` volumes are allowed (`check_restrictedVolumes.go:94-100`, v1.36.0) and serve every library run today; pulled before a step, pre-pulled by DaemonSet | about 7 GB unpacked per Mathlib version; shared by every closure that pins the version | chosen |
| A node-local store keyed by SHA-256, filled by a trusted fetcher | `hostPath` is refused (line 109); needs a CSI node plugin (`csi` is allowed), a privileged component of our own | each file once per node | at scale |
| The closure copied into each run's volume | allowed | none | no: 5 GB of network per run |
| One read-only network volume per version | Hetzner volumes attach to one node (ADR 0024, decision 5) | | no |
| The library inside the verifier image | | | no (ADR 0008, decision 1) |

1. **Assembly.** The `Library images` workflow stops building. Given a manifest SHA-256, it checks
   that a sealed attestation names the manifest under a signed head, downloads every file from the
   public API, checks each SHA-256, and writes a `FROM scratch` image with each file at its path and
   mtime, a copy of the manifest, and the manifest SHA-256 as an annotation. It runs no package
   code. It signs the image and attests the manifest as today; the hand-off pins the digest in
   stubbi/cloud. Same manifest, same digest: a test fails when it is not.
2. **Admission, once per digest.** The worker mounts each admitted image read-only, as it mounts
   library images today (ADR 0008, section 3). Before using a digest it checks that the image's
   files are exactly the manifest's (no extra, missing, linked or special file, each SHA-256
   equal), that the manifest comes from its own database with the sealed attestation above, and
   that no module root is in two packages of a closure. It records the result per digest and
   worker release, and later starts read that record. A step only mounts the digest; containerd
   checks layer digests on pull.
3. **`LEAN_PATH`** is the toolchain's library, then each package's `.lake/build/lib/lean` in the
   closure's dependency order, then the run's own libraries (docs/verification.md, "What the kernels
   load"). Projects link `.lake/packages/<name>` to the mounts. A package is mounted at the path it
   was built at, so Lake's traces hold. The attestation names each digest and manifest SHA-256, and
   the environment's `environment_image` (#168's key, ADR 0025's run key) becomes the SHA-256 of the
   closure's manifests: a rebuild with the same files keeps every key.
4. **Listing.** A run lists as usual when every module in the import closure of its own modules has
   an acceptance by each counted kernel of its profile. Otherwise ADR 0021, decision 3 still holds.
5. **At thousands of projects** this stops scaling at one stubbi/cloud pull request and one worker
   mount per digest, and at node disk (480 GB holds about 30 Mathlib versions beside the verifier).
   Then the node-local store replaces images: a CSI plugin composes a read-only directory per
   package version from files checked against the manifest, admission becomes the manifests in the
   database, and node disk an LRU. It needs its own ADR and threat model.

### 4. Access from outside

- **API.** `GET /api/v1/packages/{name}` lists the versions QED built and what the kernels did.
  `GET /api/v1/packages/{name}/{manifest}` gives the manifest; `?format=sha256sum` gives
  `sha256sum -c` lines for the build directory or for Lake's cache directory.
  `GET .../{manifest}/closure` gives the manifests of every dependency, in build order. Files come
  from ADR 0025's `GET /api/v2/artifacts/{sha256}`, moved earlier for this, with #168's download
  limits. #168's module lookups cover library modules. The MCP server gets the same operations.
- **OCI.** Each image is public, signed, and annotated with its manifest SHA-256.
- **Lake.** A system configuration (`~/.lake/config.toml`, or `LAKE_CONFIG`) names a service of
  `kind = "s3"` with an `artifactEndpoint` and a `revisionEndpoint` (`Config/LakeConfig.lean`).
  Lake fetches `{artifactEndpoint}/{scope}/{hash}.art` (`Config/Cache.lean:657-662`). v4.33.1's
  `lake cache get <mappings>` writes mappings for the root package only (`CLI/Main.lean:465`);
  `lake cache add <mappings> <package> --service=<s> --scope=<scope>` adds them for a dependency,
  and `lake build` then downloads each artifact it needs (`CLI/Main.lean:668`;
  `resolveArtifact`, `Build/Common.lean:580-601`). v4.36.0 takes `--package <name>` for both
  (`CLI/Main.lean:543`, `:744`). A package reads the cache by default and does not write to it
  (`enableArtifactCache`, `Config/PackageConfig.lean:272-289`). QED serves both endpoints under
  scope `qed/<manifest SHA-256>`, and a mappings file per package version:

  ```
  [[cache.service]]
  name = "qed"
  kind = "s3"
  artifactEndpoint = "https://qedsquare.com/lake/artifacts"
  revisionEndpoint = "https://qedsquare.com/lake/revisions"
  ```
  ```
  curl -o mathlib.jsonl https://qedsquare.com/api/v1/packages/mathlib/<manifest>/lake-mappings
  lake cache add mathlib.jsonl mathlib --service=qed --scope=qed/<manifest>   # v4.33.1
  lake cache add mathlib.jsonl --package mathlib --service=qed --scope=qed/<manifest>  # v4.36.0
  lake build
  ```
- **What Lake needs.** Without its cache, a module counts as built when its `.trace` holds the input
  hash Lake computes and its outputs exist: the `.olean` parts, `.ir` parts for a module-system
  file, `.ilean` and `.c` (`Build/Module.lean:707-727`). Lake reads a `.hash` file beside each
  output, and writes one when it is missing (`fetchFileHash`, `Build/Common.lean:401-409`), which a
  read-only mount refuses; images include them. Through its cache Lake needs the mapping and the
  artifacts, and writes the trace and `.ilean` itself.
- **Checking.** Lake checks a download only against its 64-bit hash (`Config/Cache.lean:553-559`),
  so the user checks the SHA-256: the manifest's SHA-256 is in the build run's attestation under a
  signed head (`GET /api/v1/verifications/{id}`, `GET /api/v1/log/head`), each file passes
  `sha256sum -c`, and each module record names the kernel steps that accepted it, whose commands
  can be run again on the downloaded closure. `.c`, `.ir`, `.ilean`, traces and `.hash` files are
  served as the build wrote them and say so; code compiled from them runs code no kernel checked.

### 5. The old path ends

- **ADR 0019's builds.** The workflow assembles images (step 12) and no longer builds. The pins
  stay in `deploy/environments/<id>/`; `build.sh` and `fetch.sh` move into the package run. ADR 0008,
  sections 2 and 5, and ADR 0019 are amended then. The last source-built image serves until step 16
  and is compared byte for byte with the registry's files in step 15.
- **ADR 0020, #152.** Stays a benchmark-only departure. Nothing in the registry comes from it: no
  package version is recorded from its image, and its challenge records name its image in their key,
  so no registry run finds them. Its image leaves the cluster at step 16.
- **#158.** Superseded. Its done-criteria (automatic, split, module checks, bound to the digest and
  profile, named by each run) are met by module records keyed by content, which a new image of the
  same files keeps. It is closed when step 14 merges.

## Order of work

ADR 0025's items 1 to 5 stay first. This list replaces its item 6, moves its item 7 (step timings)
before any library work, and moves `/api/v2/artifacts` from its item 12 to step 17. Each step is one
pull request; trust-boundary steps get a second reviewer.

| # | Change | Needs | Done when |
| --- | --- | --- | --- |
| 1 | #167, wait for room | | merged |
| 2 | #169, steps as a graph (ADR 0024) | 1 | merged |
| 3 | #168, module records (ADR 0023) | | merged |
| 4 | ADR 0026, one import per kernel step | | a batch of 50 modules replays in one import |
| 5 | ADR 0027, imports under gVisor | | the import share of a build step measured before and after (59 s median today) |
| 6 | ADR 0025 decision 1, step timings | 1, 2 | every step records pod wait, copies, CPU time, peak memory |
| 7 | stubbi/cloud: `qed-library` namespace, PriorityClass, preemption, quota | | a user step preempts a library pod and runs within grace period plus pod start |
| 8 | Parts in records, `qed.module-key/v2`, `qed-modcheck` parts check | 3 | new corpus attacks on library parts refused; records hold every part |
| 9 | Package run: fetch, stage, resumable build, seal | 2, 6, 7, 8 | Batteries at its pin built in `qed-library`; build time and import share measured |
| 10 | Library replay batches and records | 4, 9 | every Batteries module accepted by both counted kernels; attacks `n10` to `n19` inside a package refused |
| 11 | Package manifests, tables, `/api/v1/packages` | 10 | a script rebuilds Batteries' tree from downloads, every SHA-256 equal |
| 12 | `Library images` assembles from records | 11 | same manifest gives the same digest; no package code runs |
| 13 | Admission per digest, several package mounts, `LEAN_PATH` | 12, stubbi/cloud | corpus pairs in a Batteries environment give the core environment's verdicts; admission time measured |
| 14 | Listing by closure records; #158 closed | 13 | a Batteries pair lists; one whose closure has an unaccepted module does not |
| 15 | Mathlib and Formal Conjectures at the pins of `v4.33.1-fc-9097e2f9` | 5, 10 | CPU hours, wall time, preemptions and user p95 pod wait reported; files compared with ADR 0019's image |
| 16 | `v4.33.1-fc-9097e2f9` from registry images; ADR 0019 and #152 images withdrawn | 13, 14, 15 | the 92-pair batch lists its passing theorems; build steps no slower than the 59 s median |
| 17 | Lake endpoints, mappings, `?format=sha256sum`, `/api/v2/artifacts` | 11, 15 | a new project importing Mathlib builds no Mathlib module on v4.33.1 and v4.36.0, and every file passes `sha256sum -c` |
| 18 | Library declarations listed: batched exports, pages, sitemaps | 15, 16 | every count of Mathlib theorems on the site comes from a query |
| 19 | Retire ADR 0019's build path | 16 | the workflow has no build job |

## Consequences

- Library runs can be listed: the library's modules move from taken as given (ADR 0021, "What the
  run takes as given") to checked once per module by the counted kernels and recorded.
- Nothing compiled comes from outside QED. ADR 0005, decision 2 holds without a departure after
  step 16.
- Each Mathlib and Formal Conjectures version costs about 6 to 10 h of an idle pool and 10 GB of
  storage. A verifier release that changes a counted kernel replays every library first, about 1 h
  each with ADR 0026; until then runs on the new release do not list library results.
- stubbi/cloud gains a namespace, a PriorityClass and preemption for `qed-verify`, and one image
  pull request per package version.
- Records and the API answer for modules QED built, the same way for every package.

## Not decided here

- Reusing a build across package versions through Lake's incremental build.
- Library records for v4.36, whose counted kernels read exports.
- The node-local store of decision 3, point 5.
- Which packages beyond the current environments' closures QED builds, and in what order.
