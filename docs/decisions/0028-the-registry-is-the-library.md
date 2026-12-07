# 0028: The registry is the library

Status: proposed, 7 Dec 2026. Builds on ADR 0005, 0008, 0019, 0021, 0023 (#168), 0024 (#169), 0025
(#171), 0026 (one import per kernel step) and 0027 (imports under gVisor); the last two are being
written. Replaces item 6 of ADR 0025's order of work (#158) and changes items 7, 8, 11 and 12 (Order
of work). Each step below amends the ADRs it names when it merges.

## Context

**Library images.** A library environment is an OCI image built from a reviewed recipe
(`deploy/environments/v4.33.1-fc-9097e2f9/`) by the manual `Library images` workflow on a hosted
4-vCPU runner (`.github/workflows/library-images.yaml:27-28`, ADR 0019). Its first source build took
4 h 47 min of the job's 350 minutes (#154). Draft #152 (ADR 0020) takes Mathlib's published build
cache for one benchmark environment, a departure from ADR 0005, decision 2. Every step pod mounts
the image read-only as an image volume, the worker mounts it too (ADR 0008, section 3), and
`qed-library-warm` pulls it onto each Lean node (stubbi/cloud `deploy/apps/qed/warm.yaml:61-117`).

**Trust.** Runs take the library's compiled modules as given, so their declarations are `unchecked`
and are not listed (ADR 0021, decision 3; `crates/qed-core/src/listing.rs:86`). #158 plans one
environment replay per image, split by root.

**Module records.** #168 (ADR 0023) records challenge modules under `qed.module-key/v1`
(`crates/qed-core/src/module.rs:17`) and serves them (`crates/qed-web/src/modules.rs`). A record
holds one file, `out.olean`, of at most 64 MiB; a key names at most 64 imports (`module.rs:21-24`).

**What the library is.** At the pins of `v4.33.1-fc-9097e2f9` the import headers name 8,312 Mathlib
modules and 2,187 Formal Conjectures modules. Every Mathlib module and all 1,901 problem modules
start with `module`, and every problem module imports `Mathlib`. Lean writes such a file in parts:
`.olean`, `.olean.server`, `.olean.private`, `.ir.sig` and `.ir` (v4.33.1
`src/Lean/Environment.lean:1901-1915`). A root without the module system, as every QED run module
is, imports each module's private part (`Environment.lean:2107-2125`) and its IR parts (`:2093-2105`,
`:2190`); `leanchecker` replays the private part (`src/LeanChecker.lean:30-33`).

**Measured in production**, 7 Dec 2026: 12 sealed pairs in `v4.33.1-fc-9097e2f9`, verifier
`main-20261207183635-2125eba` (after #164).

| Step | Production | Outside gVisor |
| --- | --- | --- |
| `build:challenge`, one module (42 steps) | median 59 s, p25 53 s, p75 63 s | 18 to 23 s (#163) |
| `kernel:lean-4.33.1`, per module (11 steps of 2 to 7 modules) | median 39 s | 3.1 s (ADR 0022) |
| `kernel:lean4lean-4.33.1`, per module | median 40 s | 3.2 s (ADR 0022) |
| A whole pair | 14 to 26 min | |

About 25 to 30 s of a build step is the import of the Formal Conjectures closure, about 5 GB, under
gVisor. A kernel step runs its modules one after another in one pod; steps of 2 to 7 modules
average 18 to 53 s a module, with no fall as the count grows, so a later process in the same sandbox
imports no faster. Lean loads every module of an import closure into each process.

**Lake** at v4.33.1 and v4.36.0 has a remote artifact cache (`lake cache`, decision 4). Its hash is
64 bits (`src/lake/Lake/Build/Trace.lean:100-101`), and its help says it uses no cryptographically
secure hash (`src/lake/Lake/CLI/Help.lean:481`).

## Decision

QED builds every library module it uses, checks each with its counted kernels, and records it. Its
runs take compiled modules only from those records. People and agents outside get the same files
and the evidence for each.

### 1. QED builds and checks every package version

1. **A package version** is a package at one commit, built with one toolchain against one version of
   each dependency. Its build key is the SHA-256 of the RFC 8785 JSON of the schema
   (`qed.package-build/v1`), package, repository, commit, `lean_sha256` and each dependency's
   manifest SHA-256 (decision 2). A build key that has a manifest is not built again. The worker
   plans a closure from a recipe's pins (`pins.tsv`), dependencies first. The toolchain's modules
   (`Init`, `Std`, `Lean`, `Lake`) are a package version too, taken from the checksum-pinned release
   with no build step, and checked like the rest.
2. **Its run** is a verification of subject kind `package`. Every step that reads package files is a
   Job on the Lean pool; only lists of hashes and the manifest reach the worker.
   - `fetch:source` clones the commit with egress to its Git host and outputs the SHA-256 of every
     source file. ProofWidgets also prefetches its integrity-pinned npm packages with lifecycle
     scripts off (ADR 0019). A checkout holding a compiled file faults (ADR 0005, decision 1).
   - `stage:dependencies`: `collect` Jobs copy each dependency's files from the blob store onto the
     run's volume, each checked against its SHA-256 as it is written.
   - `build:package` runs `lake --no-cache build` with no network, the dependencies read-only at the
     paths their images use, and only the package's tree writable. At the step limit it stops Lake,
     and the next `build:package` resumes in a new sandbox; Lake rebuilds only what it had not
     finished. The last one must pass `lake --no-build build`.
   - `seal:package` mounts the tree read-only and runs only QED's code: it hashes every file, writes
     a tar of the tree (sorted paths, fixed owners and mtimes, pinned zstd at a fixed level),
     uploads each file and the tar through pre-signed URLs per SHA-256, as `collect` Jobs do, and
     outputs the manifest. The trusted side refuses a source that differs from `fetch:source`'s
     list, a module without a source, a module root of the toolchain or of another package of the
     closure (ADR 0005, decision 3), links, special files, and a module whose parts are not one
     module's (point 5). From here on the volume is mounted read-only, so later steps read the
     sealed bytes.
   - `check:modules`, then `kernel:<counted kernel>` for each counted kernel, in batches in import
     order, each sized to end within the step limit and run as one process that imports once
     (ADR 0026). Each module is replayed against exactly the import state a process of its own
     would build for it (`Imports.state` in ADR 0026's draft); reuse in decision 2 depends on it.
   - `record` (trusted) writes one module record per module with what each check did.
3. **One sandbox per package.** Steps of one module each and one build per package both pay the
   import in every Lean process, since Lake starts one per module. Steps per module add up to three
   Jobs of 4 to 7 s each (ADR 0024), about 18 s a module. With the import proportional to the
   closure (30 s for the 5 GB closure; a Mathlib module's closure is on average 13% of it by source
   size), the 10,499 modules cost:

   | | Compiling | Imports under gVisor | Pods and copies | Total |
   | --- | --- | --- | --- | --- |
   | One step per module | 19 h | 27 h | 52 h | about 98 step-hours, 8 at a time |
   | One build per package | 19 h | 27 h | none | about 46 h, Lake schedules it |
   | Same, after ADR 0027 | 19 h | a few h | none | about 22 h |

   Compiling is #154's 4 h 47 min on 4 vCPU. A model that weighs each module by its source size and
   schedules the import graph, calibrated to that build, gives Mathlib 16.4 h of it and Formal
   Conjectures 2.6 h, 0.6 h for the longest chain of imports, and Mathlib in 2.8 to 4.1 h on 6 to 4
   parallel Lean processes. These are runner-hours; step 11 measures cpx52 hours, and ADR 0025
   decision 1 whether the import is CPU time.
4. **Why one sandbox per package is sound.** The build runs code of the package and its dependencies
   with write access to the package's own tree only: dependencies are read-only, and each package
   version has its own sandbox. Afterwards `qed-modcheck` checks every module's names and constants
   (ADR 0005, decision 5), and each counted kernel replays every module's private part on top of its
   imports as Lean's import reads them. By induction over the import graph, each constant a QED run
   loads was checked by every counted kernel, within the limits under "What a run takes as given".
   Content addressing ties the replayed bytes to the bytes a run loads: the manifest names each
   file's SHA-256, and admission checks each image against it (decision 3). The build decides the
   link from source to module, as in ADR 0023's threat model: a package's code, or a dependency's
   tactic, can make a module compile to other well-typed declarations, and the page shows the
   declarations the module holds. ADR 0008, section 5 kept builds off the Lean pool so that modules
   came from a signed build. With every module replayed, the builder is trusted for that link only.
5. **Parts.** A record covers every part Lean wrote. `qed-modcheck` gains a parts check: a module is
   one `.olean`, or `.olean`, `.olean.server` and `.olean.private` whose first part says it is a
   module-system file and whose parts name the same imports, with or without `.ir.sig` and `.ir`;
   anything else fails the step. Lean's import reads the IR parts, and no kernel checks them. This
   closes ADR 0005, decision 4 for library modules. A module-system project outside QED loads the
   exported parts, which no counted kernel replays; the API says so until a replay of them exists.
6. **Low priority, enforced.** A PriorityClass's value and `preemptionPolicy` cannot change
   (Kubernetes v1.36.0 `pkg/apis/scheduling/validation/validation.go:66-67`), so nothing is mutated:
   - Namespace `qed-library`: its own quota, LimitRange, Role for the worker, default-deny policies,
     egress for `fetch:source` and `collect`, and the `qed-verify-sandboxed` rules. A quota scoped by
     PriorityClass matches pods only (`core/v1/types.go:7813-7814`); in `qed-verify`, library Jobs
     and volumes would count against the users' `count/jobs.batch` and `persistentvolumeclaims`.
   - PriorityClass `qed-library` at -5, `Never`: below the users, above the autoscaler's cutoff of
     -10, so it may start Lean nodes up to `qed_lean_max_nodes` (4).
   - PriorityClass `qed-step` at -1, `PreemptLowerPriority`, for user steps and their `collect`
     Jobs; `qed-verify` stays for the warm DaemonSets and older pods. The admission rule
     (`verify.yaml:125-128`) admits `qed-verify` or `qed-step` in `qed-verify`, and `qed-library`
     only in `qed-library`. This weakens guarantee row 53 ("never preempts"): a user step may now
     preempt, on the tainted pool only, where the only lower pods are library pods. Row 48 gains the
     namespace in QED's holds.
   - Jobs keep `backoffLimit: 0` (`crates/qed-worker/src/kube/spec.rs:174`). A library pod that ends
     with condition `DisruptionTarget`, reason `PreemptionByScheduler` (`core/v1/types.go:3534`,
     `:3573`), is started again as a new Job on the same volume after #167's wait
     (`jobs::wait_for_room`), using no attempt. Lake resumes the build; a kernel batch records
     nothing until it ends.
   - The gate is read at each lease: the worker leases a library job (class `B`, capped in
     `QED_CLASSES`) only while no user job is queued and the user steps' p95 wait for their pod over
     the last hour (ADR 0025 decision 1) is under 10 s. The queue metrics get a class label;
     `QedQueueStuck` (oldest job over 2 h) leaves class `B` out, and `QedLibraryStuck` fires when the
     oldest library job is 48 h old or a package run faults twice.
7. **Capacity and cost.** A library pod requests 20 GiB and 8 CPU, one to a cpx52 (22.3 GiB), and
   runs 4 to 6 Lean processes as memory allows. On an idle pool of four nodes:

   | Phase | Inputs | Wall |
   | --- | --- | --- |
   | Mathlib, one pod | 2.8 to 4.1 h compiling (point 3); 9 h of imports, spread over the processes or not | 4 to 13 h |
   | Formal Conjectures, 4 shards, each staging Mathlib | 2.6 h compiling, 18 h of imports | 1 to 5 h |
   | Replay, two kernels, 4 pods, with ADR 0026 | 10,499 × 2 × 1 to 3 s = 5.8 to 17.5 h | 1.5 to 4.4 h |
   | Stage, seal, upload | 6.5 GB per shard and once to the bucket | under 1 h, step 11 measures it |

   About 7 to 22 h and 15 to 50 cpx52-hours, €2 to €7 at €100.99 a month per node (stubbi/cloud
   `deploy/apps/qed/README.md:934`). The 1 to 3 s comes from small modules; lean4lean went past
   5.5 GB on 57 Mathlib modules (`docs/engine-status.md:106-107`), so its batches are sized by
   measurement. Without ADR 0026 each module pays its import again, about 80 h more. A version is
   built once, when an environment first pins it; today that is one closure. Each change to a
   counted kernel replays every held version, 1.5 to 4.4 h each.

### 2. A package version in the registry

1. **The manifest** (`qed.package-version/v1`, RFC 8785 JSON, identified by its SHA-256) holds only
   the build's inputs and outputs: package, repository, commit, toolchain, `lean_sha256`, build key,
   each dependency's manifest SHA-256, the mount path (`/opt/lib/<package>/<build key prefix>`),
   the tar's SHA-256, and every file with its path, SHA-256, size, Lake's hash and role: `module`
   (a part Lean reads), `lake` (`.ilean`, `.c`, `.trace`, `.hash`, the mappings file; checked by no
   kernel) or `source`; for each module its name, key, imports as `qed-modcheck` read them, and
   parts. It names no run, date or mtime, and holds no verdict: the package run's attestation names
   the manifest, never the reverse. Mathlib's is a few MB.
2. **Module records** (`module_records`, extended additively) gain one record per package version
   and module with its parts, and the key `qed.module-key/v2`: #168's fields with `environment` the
   toolchain's core environment, `environment_image` empty, and `imports` replaced by
   `closure_sha256`, the SHA-256 of the sorted list of every module of its import closure with each
   part's SHA-256. A key is an index; two builds of one key may differ in bytes, and both are kept.
   A record holds its checks: `qed-modcheck`'s result and tool SHA-256, and per counted kernel the
   result, tool SHA-256, replay step and attestation.
3. **Blobs** go into the artifacts bucket under `sha256/<two hex>/<hex>` (`blob.rs:18-19` on #168),
   so a file two versions share is stored once. Nothing removes them. A Mathlib and Formal
   Conjectures version is about 10 GB, from Mathlib's 6.5 GB build (`docs/engine-status.md`). The
   bucket becomes the only source of library bytes, and it has no backup yet (stubbi/cloud
   `deploy/apps/qed/README.md:383-388`); step 14 adds one with a restore drill.
4. **Evidence.** The package run's attestation is sealed and logged like any run, under a signed
   head (ADR 0015) anchored in Rekor. It states: this package at this commit, with this toolchain
   and these dependency manifests, was built in these sandboxes into the files of this manifest;
   `qed-modcheck` with this binary passed these modules; each counted kernel with this binary
   accepted these modules and rejected or did not reach these. A replay by a new binary is a run of
   its own that adds checks to the same records.
5. **Upgrades.** A kernel's result on a module is a function of its binary, the module's bytes and
   its closure's bytes, given point 2 of decision 1; `qed-modcheck`'s result is a function of its
   binary and the module's bytes. A check is reused exactly when these match and the binary is the
   current release's. Builds are not reused: every package version builds from source. Keys
   cascade, since a key names the whole closure. Method: the import graph from the headers at the
   pins (a lower bound), and for k Mathlib modules drawn at random, 200 draws, the median share whose
   closure holds one of them. Inside Mathlib the median module has 33 transitive dependents, the
   root module `Mathlib` included; ten changed modules reach 66% of Mathlib and fifty reach 94%, and
   any change reaches the 1,901 problem modules through `Mathlib`. So a Mathlib bump rebuilds and
   replays most of Mathlib and all of Formal Conjectures. What carries over is whole package
   versions: a bump that keeps Batteries, Aesop, Qq, ProofWidgets and Plausible builds none of them,
   and a Formal Conjectures commit on the same Mathlib builds only Formal Conjectures. Replays carry
   over only if Lean writes the same bytes for the same inputs; step 18 measures that.

### 3. Steps get modules from images assembled from records

| Way | `restricted`, gVisor, step limit, disk | Now |
| --- | --- | --- |
| An image per package version | `image` volumes allowed (`check_restrictedVolumes.go:94-100`, v1.36.0), in use by every library run; pre-pulled; about 7 GB per Mathlib version, shared by every closure that pins it | chosen |
| A node-local store keyed by SHA-256 | `hostPath` refused (line 109); a CSI node plugin (`csi` allowed) is a privileged component of our own; each file once per node | at scale |
| The closure copied into each run's volume | 5 GB of network per run | no |
| A read-only network volume per version | Hetzner volumes attach to one node (ADR 0024, decision 5) | no |
| The library in the verifier image | ADR 0008, decision 1 | no |

1. **Assembly.** The `Library images` workflow stops building. Given a manifest SHA-256, it checks
   that a sealed attestation under a signed head names the manifest, downloads the manifest and the
   tar, checks every file of the tar against the manifest, and pushes an image of the tar's layer
   and a layer holding the manifest, annotated with its SHA-256. It runs no package code, signs and
   attests as today, and the hand-off pins the digest in stubbi/cloud. A test fails when one
   manifest gives two digests.
2. **Admission, once per digest, as a Job.** An `admit` Job on a Lean node mounts the image
   read-only, runs only QED's code, and outputs the path, SHA-256, size and type of every file. The
   worker compares that list with the manifest in its own database: no extra, missing, linked or
   special file, each SHA-256 equal. It also checks that the manifest's attestation is sealed and
   logged, and that no module root is in two packages of a closure, and records the result per
   digest and verifier release (a migration). The worker mounts no package image, so its pod
   template does not change per digest, and it learns environments from manifests. The list is as
   trustworthy as a kernel's exit code: a pod that ran only QED's code on read-only input. A step
   only mounts the digest; containerd checks layer digests on pull.
3. **`LEAN_PATH`** is the toolchain's library, each package's `.lake/build/lib/lean` in dependency
   order, then the run's own libraries (docs/verification.md, "What the kernels load"). Projects
   link `.lake/packages/<name>` to the mounts, at the path each package was built at. Lake decides
   up to date by hash and reads mtimes only in `--old` mode (`Build/Common.lean:213-223`), so the
   fixed mtimes of the tar keep a package built; step 16 checks it with `lake --no-build build`. The
   `environment_image` of #168's key and ADR 0025's run key becomes the SHA-256 of the closure's
   manifests, which changes only when a package version does.
4. **Listing.** At the start of a run the worker looks up, for every module in the import closure of
   the run's own modules, toolchain modules included, the current `qed-modcheck` pass and an
   acceptance by each counted kernel of the run's profile. The attestation names the package run
   attestations those checks come from, per kernel. A run lists as usual when they cover its closure.
   Otherwise ADR 0021, decision 3 holds, and a later re-verification lists it once they do.
5. **At thousands of projects** images stop scaling at one stubbi/cloud pull request per digest and
   at node disk (480 GB holds about 30 Mathlib versions beside the verifier). A node-local store
   then replaces them: a CSI plugin composes a read-only directory per package version from files
   checked against the manifest, and node disk becomes an LRU. It needs its own ADR and threat model.

### 4. Access from outside

- **API.** `GET /api/v1/packages/{name}` lists the versions QED built and their checks.
  `GET /api/v1/packages/{name}/{manifest}` gives the manifest, and `?format=sha256sum` gives
  `sha256sum -c` lines for the build directory or for Lake's cache directory. `.../closure` gives
  every dependency's manifest in build order. Files come from ADR 0025's
  `GET /api/v2/artifacts/{sha256}`, moved earlier; a large public file answers with a redirect to
  the bucket or ADR 0025's CDN, so package bytes never pass through the app nodes. #168's lookups
  cover library modules. The MCP server gets the same operations.
- **OCI.** Each image is public, signed, and annotated with its manifest SHA-256.
- **Lake.** A system configuration (`~/.lake/config.toml` or `LAKE_CONFIG`) names a service of
  `kind = "s3"` with an `artifactEndpoint` and a `revisionEndpoint` (`Config/LakeConfig.lean`);
  Lake fetches `{artifactEndpoint}/{scope}/{hash}.art` (`Config/Cache.lean:657-662`). A build
  fetches lazily (`resolveArtifact`, `Build/Common.lean:580-601`), checks only Lake's 64-bit hash
  (`Config/Cache.lean:553-559`), and then runs the library's code while it elaborates the user's
  files. So the files are downloaded, then checked, then built. `lake cache get <mappings> --scope`
  downloads every artifact at once (v4.33.1 `CLI/Main.lean:477-499`), for the root package;
  v4.36.0 takes `--package` (`:543`). `lake cache add <mappings> <package>` (v4.33.1 `:668`;
  v4.36.0 `--package`, `:744`) gives a dependency the mappings; without `--service`, nothing is
  fetched later. QED serves both endpoints under scope `qed/<manifest SHA-256>`:

  ```
  [[cache.service]]
  name = "qed"
  kind = "s3"
  artifactEndpoint = "https://qedsquare.com/lake/artifacts"
  revisionEndpoint = "https://qedsquare.com/lake/revisions"
  ```
  ```
  q=https://qedsquare.com/api/v1/packages/mathlib/<manifest>
  curl -o mathlib.jsonl "$q/lake-mappings"
  curl -o sums "$q?format=sha256sum&layout=lake-cache"   # mathlib.jsonl, artifacts/<hash>.<ext>
  grep ' mathlib.jsonl$' sums | sha256sum -c -
  lake cache get mathlib.jsonl --service=qed --scope=qed/<manifest>   # v4.36.0: --package mathlib
  grep -v ' mathlib.jsonl$' sums | (cd "$(lake env printenv LAKE_CACHE_DIR)" && sha256sum -c -)
  lake cache add mathlib.jsonl mathlib                                # v4.36.0: --package mathlib
  lake build
  ```
- **What Lake needs.** Without its cache, a module counts as built when its `.trace` holds the input
  hash Lake computes and its outputs exist (`checkHashUpToDate'`, `Build/Common.lean:213-223`): the
  `.olean` parts, the IR parts of a module-system file, `.ilean` and `.c`
  (`ModuleOutputDescrs.resolve`, `Build/Module.lean:707-727`). Lake reads a `.hash` file beside each
  output and writes one when it is missing (`fetchFileHash`, `Build/Common.lean:401-409`), which a
  read-only mount refuses; images include them. Through its cache Lake needs the mapping and the
  artifacts. Step 20 checks that Lake computes the same input hashes at another path.
- **Checking.** The manifest's SHA-256 is in the build run's attestation under a signed head
  (`GET /api/v1/verifications/{id}`, `GET /api/v1/log/head`); each file passes `sha256sum -c`; each
  module record names the steps that checked it, whose commands can be run again on the downloaded
  closure. `.c`, `.ilean`, traces and `.hash` files are served as the build wrote them and say so.

### 5. The old path ends

- **ADR 0019's builds.** The workflow assembles images (step 15) and no longer builds. The pins stay
  in `deploy/environments/<id>/`; `build.sh` and `fetch.sh` move into the package run. ADR 0008,
  sections 2, 3 and 5, and ADR 0019 are amended then. The last source-built image serves until
  step 19 and is compared byte for byte with the registry's files in step 18.
- **ADR 0020, #152.** Stays a benchmark-only departure. No package version comes from its image,
  and its challenge records name its image in their key, so no registry run finds them. Its image
  leaves the cluster at step 19.
- **#158.** Superseded. Its done-criteria (automatic, split, module checks, bound to the digest and
  profile, named by each run) are met by records keyed by content, named per kernel in each run's
  attestation. It is closed with step 17.

## What a run takes as given

Amends ADR 0021, "What the run takes as given", at step 17. A listing in a registry environment
means each constant of the run's closure had its type and value checked by every counted kernel,
except constants marked unsafe or partial, which both replays skip (v4.33.1
`src/Lean/Replay.lean:179-181`). Still taken as given:

- environment extension entries (instances, simp sets, attributes) and IR, which no kernel checks;
- Lean's reader of compiled files, which does not validate them (ADR 0005, Consequences). A file
  crafted against it controls the process that reads it, a kernel's included. It already read
  every run's own modules; it now reads files any package build wrote, where before it read only
  library files from the hosted build;
- the kernels and `qed-modcheck`, by their SHA-256;
- the link from each module's source to its bytes, which rests on QED's sandboxed build;
- the toolchain release's files as bytes, pinned by checksum; their modules are replayed too.

## Order of work

ADR 0025's items 1 to 5 stay first. This list replaces its item 6, moves its item 7 (step timings)
before library work and its `/api/v2/artifacts` (item 12) to step 13, and amends items 8 and 11,
which assume one library image per environment, at step 19. One pull request per step; steps on the
trust boundary or in stubbi/cloud's policies get a second reviewer.

| # | Change | Needs | Done when |
| --- | --- | --- | --- |
| 1 | #167, wait for room | | merged |
| 2 | #169, steps as a graph (ADR 0024) | 1 | merged |
| 3 | #168, module records (ADR 0023) | | merged |
| 4 | ADR 0026, one import per kernel step | | a batch of 50 modules replays in one import |
| 5 | ADR 0027, imports under gVisor | | import share of a build step measured before and after (59 s median today) |
| 6 | ADR 0025 decision 1, step timings | 1, 2 | every step records pod wait, copies, CPU time, peak memory |
| 7 | stubbi/cloud: `qed-library` namespace, quota, RBAC, egress and `collect` policies; classes `qed-library`, `qed-step`; admission rule; guarantee rows 48, 53 | | policy tests cover both classes and the namespace; nothing uses them yet |
| 8 | Executor: library Jobs in `qed-library`, their class and resources; user steps on `qed-step`; restart after preemption; the lease gate; queue metrics by class | 1, 6, 7 | fake-cluster tests: a preempted step restarts on its volume with no attempt; no library lease while a user job waits |
| 9 | stubbi/cloud: `QedQueueStuck` without class `B`, `QedLibraryStuck` | 8 | `vmalert-tool` tests for both |
| 10 | Parts in records, `qed.module-key/v2`, the parts check | 3 | new corpus attacks on parts refused; records hold every part |
| 11 | Package run: fetch, stage, resumable build, seal as a Job, uploads; migration for subject kind `package` and package versions | 2, 8, 10 | Batteries built in `qed-library`; build, import, upload times and one preemption measured |
| 12 | Replay batches, records with their checks, the toolchain's records | 4, 11 | Batteries and the v4.33.1 toolchain accepted by both kernels; attacks `n10` to `n19` inside a package refused |
| 13 | `/api/v1/packages`, `/api/v2/artifacts` with redirects | 12 | a script rebuilds Batteries' tree from downloads, every SHA-256 equal |
| 14 | stubbi/cloud: backup of the artifacts bucket and a scheduled restore drill (owner: credentials, retention) | | the drill restores and checks digests, and alerts on failure |
| 15 | `Library images` assembles from the tar | 13 | one manifest gives one digest; no package code runs |
| 16 | `admit` Job and record per digest; environments from manifests; several mounts, `LEAN_PATH` | 15, stubbi/cloud | corpus pairs in a Batteries environment give the core environment's verdicts |
| 17 | Listing from checks named in the attestation; ADR 0021 amended; #158 closed | 12, 16 | a Batteries pair lists; one whose closure has an unchecked module does not |
| 18 | Mathlib and Formal Conjectures at the pins of `v4.33.1-fc-9097e2f9` | 5, 9, 12 | hours, cost, preemptions and user p95 pod wait reported; files compared with ADR 0019's image |
| 19 | `v4.33.1-fc-9097e2f9` from registry images; ADR 0019 and #152 images withdrawn; ADR 0025 items 8, 11 amended | 14, 16, 17, 18 | the 92-pair batch lists its passing theorems; build steps no slower than 59 s median |
| 20 | Lake endpoints and mappings, `?format=sha256sum` | 13, 18 | a new project importing Mathlib builds no Mathlib module on v4.33.1 and v4.36.0 after the check |
| 21 | Library declarations listed: batched exports, pages, sitemaps | 18, 19 | every count of Mathlib theorems on the site comes from a query |
| 22 | Retire ADR 0019's build path | 19 | the workflow has no build job |

## Consequences

- Library runs can be listed, within "What a run takes as given".
- No library module comes from outside QED. ADR 0005, decision 2 holds without a departure after
  step 19; the toolchain's modules come from its release and are replayed like the rest.
- A Mathlib and Formal Conjectures version costs 7 to 22 h of an idle pool, €2 to €7, and 10 GB of
  storage. A change to a counted kernel replays every held version before listings resume.
- Effect on other apps: package files never pass through the app nodes. The worker on the app pool
  reads manifests of a few MB and about 10,500 records a version, and no longer mounts libraries.
  Library work runs on QED's tainted pool, where only QED pods can be preempted.
- stubbi/cloud gains a namespace, two PriorityClasses, a weaker row 53, alerts, a bucket backup, and
  one image pull request per package version.

## Not decided here

- Reusing a build across package versions through Lake's incremental build.
- Library records for v4.36, whose counted kernels read exports.
- The node-local store of decision 3, point 5.
- Which packages beyond the current environments' closures QED builds, and in what order.
