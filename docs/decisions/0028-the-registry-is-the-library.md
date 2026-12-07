# 0028: The registry is the library

Status: proposed, 7 Dec 2026. Builds on ADR 0005, 0008, 0019, 0021, 0023 (#168), 0024 (#169), 0025
(#171), 0026 (one import per kernel step, being written) and 0027 (exclusive file access for step
mounts, #173). Replaces item 6 of ADR 0025's order of work (#158) and changes items 7, 8, 11 and 12.
Each step of the order of work amends the ADRs it names when it merges.

## Context

**Library images.** A library environment is an OCI image built from a reviewed recipe
(`deploy/environments/v4.33.1-fc-9097e2f9/`) by the manual `Library images` workflow on a hosted
4-vCPU runner (`.github/workflows/library-images.yaml:27-28`, ADR 0019). Its first source build took
4 h 47 min of the job's 350 minutes (#154). Draft #152 (ADR 0020) takes Mathlib's published build
cache for one benchmark environment, a departure from ADR 0005, decision 2. Step pods and the worker
mount the image read-only (ADR 0008, section 3); `qed-library-warm` pulls it onto each Lean node
(stubbi/cloud `warm.yaml:61-117`) and, at 64 MiB, keeps almost none of it in the page cache (#173).

**Trust.** Runs take the library's compiled modules as given, so their declarations are `unchecked`
and are not listed (ADR 0021, decision 3; `crates/qed-core/src/listing.rs:86`). #158 plans one
environment replay per image. #168 (ADR 0023) records challenge modules under `qed.module-key/v1`
(`crates/qed-core/src/module.rs:17`): one file, `out.olean`, and at most 64 imports (`:21-24`).

**What the library is.** At the pins of `v4.33.1-fc-9097e2f9` the import headers name 8,312 Mathlib
modules and 2,187 Formal Conjectures modules; the toolchain and the other packages add about 2,200.
Every Mathlib module and all 1,901 problem modules start with `module`, and every problem module
imports `Mathlib`. Lean writes such a file in parts: `.olean`, `.olean.server`, `.olean.private`,
`.ir.sig` and `.ir` (v4.33.1 `src/Lean/Environment.lean:1901-1915`). A root without the module
system, as every QED run module is, imports each module's private part (`Environment.lean:2107-2125`)
and its IR parts (`:2093-2105`, `:2190`); `leanchecker` replays the private part
(`src/LeanChecker.lean:30-33`).

**Measured in production** on 7 Dec 2026, 12 sealed pairs in `v4.33.1-fc-9097e2f9` (verifier
`main-20261207183635-2125eba`, after #164): a `build:challenge` step of one module took a median of
59 s (42 steps, p25 53 s, p75 63 s; 18 to 23 s outside gVisor, #163); the counted kernels took a
median of 39 and 40 s per module (3.1 and 3.2 s natively, ADR 0022); a pair took 14 to 26 min.
About 25 to 30 s of a build step is the import of the Formal Conjectures closure, about 5 GB, under
gVisor. Steps of 2 to 7 kernel processes average 18 to 53 s a module with no fall as the count
grows, so a later process in the same sandbox imports no faster. `import Mathlib` makes 311,309
`statx` calls, 269,316 of them failed `LEAN_PATH` probes, 32 per module (#173). ADR 0027 lowers the
cost of each call by about 20 to 30% on a quiet node and about 5% under load.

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
   plans a closure from a recipe's pins (`pins.tsv`), dependencies first, one run per package
   version. The toolchain's modules (`Init`, `Std`, `Lean`, `Lake`) are a package version too, taken
   from the checksum-pinned release with no build step, and checked like the rest.
2. **Its run** is a verification of subject kind `package`. Every step that reads package files is a
   Job on the Lean pool, and a run's pods share one node and one volume (ADR 0024, decision 5).
   - `fetch:source` clones the commit with egress to its Git host and outputs the SHA-256 of every
     tracked file. A checkout holding a compiled file faults (ADR 0005, decision 1).
   - `fetch:js` and `build:js`, for a package with a JavaScript build (ProofWidgets): the fetch
     downloads a checksum-pinned Node.js release and the npm packages of the lockfile by their
     integrity, from `nodejs.org` and `registry.npmjs.org` only, onto the run's volume. The build
     runs that Node.js from the volume with no network and lifecycle scripts off, as ADR 0019's
     recipe does (`build.sh:10-20`). The verifier image stays the only container image.
   - `stage:dependencies`: `collect` Jobs copy each dependency's files from the blob store onto the
     volume, each checked against its SHA-256 as it is written.
   - `build:package` runs `lake --no-cache build` with no network, the dependencies read-only, and
     only the package's tree writable. At the step limit it stops Lake, and the next `build:package`
     resumes on the same volume; Lake rebuilds only what it had not finished. The last one must pass
     `lake --no-build build`. After each one, the run checkpoints the tree (point 6).
   - `seal:hash` mounts the tree read-only and runs only QED's code: it outputs the path, mode, size
     and SHA-256 of every file, and nothing else. The trusted side refuses a list longer than
     500,000 files or 256 MiB before it parses it, and refuses: a source file whose SHA-256 differs
     from `fetch:source`'s or that the commit does not hold; a module without a source; a module root
     of the toolchain or of another package of the closure (ADR 0005, decision 3); a file that fits
     no role (`.lake/config`, executables, native libraries, `.ltar`); a link other than
     `.lake/packages/<dependency>` to the dependency's path; a special file; a mode other than 0644
     for files and 0755 for directories; a name with a newline or starting with `.wh.`; a file over
     1 GiB. Lake's `.hash` files are left out; assembly writes them from the manifest.
   - `seal:upload`: for the SHA-256s the bucket does not hold yet, the worker issues one pre-signed
     PUT per key, under the run's prefix in the staging bucket, expiring with the Job, at most 1,000
     to a Job. Each Job uploads its batch and is idempotent, so a lost one is redone alone. Each PUT
     carries the key as `x-amz-checksum-sha256`. If the bucket refuses a body that does not match
     (step 14 tests Hetzner), the upload is checked; if not, a `check:uploads` Job with read URLs only
     hashes each object. Then the worker copies each object to `sha256/` in the artifacts bucket,
     server-side. From here on the volume is read-only, so later steps read the sealed bytes.
   - `check:modules` runs `qed-modcheck` (ADR 0005, decision 5, and point 5 below) and outputs, per
     module, its imports and Lake's hash of each output (`computeFileHash`, never a `.hash` file).
     The trusted side computes each key from those imports and its hash list, and writes the
     manifest (decision 2). A dependent package's run may start from here.
   - `kernel:<counted kernel>` for each counted kernel, in batches in import order, each sized to end
     within the step limit and run as one process that imports once (ADR 0026), each module against
     exactly the import state a process of its own would build (`Imports.state` in ADR 0026's
     draft). A batch has one exit code. Its modules count as accepted only when it exits 0; a batch
     that fails is split in halves and run again until each failing module stands alone.
   - `record` (trusted) writes one module record per module with its checks (decision 2).
3. **One sandbox per package.** Steps of one module each and one build per package both pay the
   import in every Lean process, since Lake starts one per module. Steps per module add up to three
   Jobs of 4 to 7 s each (ADR 0024), about 18 s a module. With the import proportional to the
   closure (30 s for the 5 GB closure; a Mathlib module's closure is on average 13% of it by source
   size), the 10,499 Mathlib and Formal Conjectures modules cost 19 h of compiling and 27 h of
   imports either way (19 to 26 h with ADR 0027). Steps per module add 52 h of pods and copies:
   about 98 step-hours at 8 steps at a time, against about 46 h that Lake schedules. Compiling is
   #154's 4 h 47 min on 4 vCPU; a model that weighs each module by its source size, calibrated to
   it, gives Mathlib 16.4 h and Formal Conjectures 2.6 h, and Mathlib in 2.8 to 4.1 h on 6 to 4
   parallel Lean processes. Step 20 measures cpx52 hours; ADR 0025 decision 1, the CPU of imports.
4. **Why one sandbox per package is sound.** The build runs code of the package and its dependencies
   with write access to the package's own tree only. Afterwards `qed-modcheck` checks every module's
   names, constants and parts, and each counted kernel replays every module's private part on top of
   its imports as Lean's import reads them. By induction over the import graph, each constant a QED
   run loads was checked by every counted kernel, within "What a run takes as given". Content
   addressing ties the replayed bytes to the bytes a run loads: the records name each file's
   SHA-256, and admission checks each image against them (decision 3). The build decides the link
   from source to module, as in ADR 0023's threat model: a package's code, or a dependency's tactic,
   can make a module compile to other well-typed declarations, and the page shows the declarations
   the module holds. ADR 0008, section 5 kept builds off the Lean pool so that modules came from a
   signed build; with every module replayed, the builder is trusted for that link only.
5. **Parts.** A record covers every part Lean wrote. `qed-modcheck` gains a parts check: a module is
   one `.olean`, or `.olean`, `.olean.server` and `.olean.private` whose first part says it is a
   module-system file and whose parts name the same imports, with or without `.ir.sig` and `.ir`;
   anything else fails the step. Lean's import reads the IR parts, and no kernel checks them. This
   closes ADR 0005, decision 4 for library modules. A module-system project outside QED loads the
   exported parts, which no counted kernel replays; the API says so until a replay of them exists.
6. **A library run waits; it never starts over.** #167 marks a run abandoned when it waits for room
   (`qed-core/src/db/jobs.rs:392-395` on its branch), the reaper deletes the volumes of runs that
   are not running every minute, ten minutes unschedulable counts as no room, and `QED_ROOM_WAIT_SECS`
   fails a job at six hours (`docs/verification.md:355, 376, 394` there). A library run is exempt
   from all four. A library pod that ends with condition `DisruptionTarget`, reason
   `PreemptionByScheduler` (Kubernetes v1.36.0 `core/v1/types.go:3534`, `:3573`), or that waits for
   room, is started again as a new Job of the same step on the same volume, using no attempt; Jobs
   keep `backoffLimit: 0` (`crates/qed-worker/src/kube/spec.rs:174`). After each `build:package`,
   the run hashes the tree and uploads the files the bucket lacks, as `seal:upload` does. A run
   whose volume is lost stages that checkpoint and resumes Lake from it; the checkpoint is build
   state, which nothing trusts. `QedLibraryStuck` fires at 48 h. Its first check: whether user steps
   held all four Lean nodes (`qed_lean_max_nodes`), in which case the run waits by design and a
   pull request may lower the user classes' caps for a while; otherwise the run's last step log.
7. **Low priority, enforced.** A PriorityClass's value and `preemptionPolicy` cannot change
   (Kubernetes v1.36.0 `pkg/apis/scheduling/validation/validation.go:66-67`), so nothing is mutated.
   - Namespace `qed-library`: its own quota, LimitRange, Role for the worker, default-deny policies,
     egress for `fetch:*` and `collect`, and the `qed-verify-sandboxed` rules, whose binding matches
     only `qed-verify` today (`verify.yaml:190-193`). A quota scoped by PriorityClass matches pods
     only (`core/v1/types.go:7813-7814`); in `qed-verify`, library Jobs and volumes would count
     against the users' `count/jobs.batch` and `persistentvolumeclaims`.
   - PriorityClass `qed-library` at -5, `Never`, above the autoscaler's cutoff of -10. PriorityClass
     `qed-step` at -1, `PreemptLowerPriority`, for user steps and their `collect` Jobs
     (`worker.yaml:92`); `qed-verify` stays for the warm DaemonSets and older pods. The admission
     rule admits `qed-verify` or `qed-step` in `qed-verify`, and `qed-library` only in `qed-library`.
   - These weaken stubbi/cloud guarantees, each named in its pull request: row 53 ("never preempts":
     a user step may preempt, on the tainted pool only, where the only lower pods are library pods)
     and row 48 (QED's classes are no longer exactly `qed` and `qed-verify`, both `Never`; QED gains
     a namespace, a RoleBinding and objects in its reviewed list). Row 76 changes at step 21.
   - The lease gate is read from the queue at each lease: the worker leases a library job (class
     `B`, capped in `QED_CLASSES`, `worker.yaml:103`) only while no user job is queued and the user
     steps' p95 wait for their pod over the last hour (ADR 0025 decision 1) is under 10 s.
   - Alerts: class `B` is left out of `QedQueueStuck`, `QedQueueNotMoving`,
     `QedQueueFreshnessBurnRate` and the queue SLO. `qed_runs_total` gains a `kind` label, and
     `QedVerificationFaultsRising` leaves `package` out. `QedLibraryStuck` fires when the oldest
     library job is 48 h old or two package runs faulted within a day.
8. **Capacity and cost.** A library pod requests 20 GiB and 8 CPU, one to a cpx52 (22.3 GiB), and
   runs 4 to 6 Lean processes as memory allows. A run stays on one node; independent package runs
   use others. Formal Conjectures' run starts once Mathlib's files are uploaded, beside Mathlib's
   replay. On an idle pool:

   | Run, on its own node | Inputs | Wall |
   | --- | --- | --- |
   | Toolchain and small packages | about 2,200 modules | under 2 h |
   | Mathlib build | 2.8 to 4.1 h compiling (point 3); 9 h of imports, spread over the processes or not | 4 to 13 h |
   | Mathlib seal, upload | 66,000 files, 6.5 GB | under 1 h, measured in step 20 |
   | Mathlib replay, both kernels at once | 8,312 × 1 to 3 s each, with ADR 0026 | 2.3 to 6.9 h |
   | Formal Conjectures, all steps | 2.6 h compiling, 18 h of imports, 2,187 × 1 to 3 s | 5 to 23 h |

   In all about 10 to 36 h, and 12 to 44 cpx52-hours, €2 to €6 at €100.99 a month per node
   (stubbi/cloud `deploy/apps/qed/README.md:934`). The 1 to 3 s comes from small modules; lean4lean
   went past 5.5 GB on 57 Mathlib modules (`docs/engine-status.md:106-107`), so batches are sized by
   measurement. Without ADR 0026 each module pays its import again: 2 × 27 h = 54 h more. A version
   is built once, when an environment first pins it; a change to a counted kernel replays them all.

### 2. A package version in the registry

1. **The manifest** (`qed.package-version/v1`, RFC 8785 JSON, identified by its SHA-256) is written
   by the trusted side from its hash list and `check:modules`' output. It holds the build's
   inputs and outputs only: package, repository, commit, toolchain, `lean_sha256`, build key, each
   dependency's manifest SHA-256, the mount path, and every file with its path, mode, SHA-256, size,
   Lake's hash and role: `module` (a part Lean reads), `lake` (`.ilean`, `.c`, `.trace`; checked by
   no kernel) or `source`; for each module its name, key, imports and parts. It names no
   run, date or mtime, and no verdict: the package run's attestation names the manifest.
2. **Module records** (`module_records`, extended additively) gain one record per package version
   and module with its parts, and the key `qed.module-key/v2`: #168's fields with `environment` the
   toolchain's core environment, `environment_image` empty, and `imports` replaced by
   `closure_sha256`, the SHA-256 of the sorted list of every module of its import closure with each
   part's SHA-256. A key is an index; two builds of one key may differ in bytes, and both are kept.
   A record holds its checks: `qed-modcheck`'s result and binary SHA-256, and per counted kernel the
   result, binary SHA-256, batch step and attestation.
3. **Blobs** go into the artifacts bucket under `sha256/<two hex>/<hex>` (`blob.rs:18-19` on #168),
   beside every log and export, so a file two versions share is stored once. Nothing removes them,
   which is why nothing reaches `sha256/` before its bytes were checked (point 2 of decision 1). A
   Mathlib and Formal Conjectures version is about 10 GB. The bucket becomes the only source of
   library bytes and has no backup yet (stubbi/cloud `deploy/apps/qed/README.md:383-388`); step 15
   adds one with a restore drill.
4. **Evidence.** The package run's attestation is sealed and logged like any run, under a signed
   head (ADR 0015) anchored in Rekor. It states: this package at this commit, with this toolchain
   and these dependency manifests, was built in these sandboxes into the files of this manifest;
   `qed-modcheck` with this binary passed these modules; each counted kernel with this binary
   accepted these modules and rejected or did not reach these. A replay by a new binary is a run of
   its own that adds checks to the same records.
5. **Upgrades.** A kernel's result on a module is a function of its binary, the module's bytes and
   its closure's bytes, given the import state of point 2 of decision 1; `qed-modcheck`'s result is
   a function of its binary and the module's bytes. A check is reused exactly when these match and
   the binary is the current release's. Builds are not reused: every package version builds from
   source. Keys cascade, since a key names the whole closure. In the import graph of the headers at
   the pins (a lower bound), the median Mathlib module has 33 transitive dependents, the root module
   `Mathlib` included; k random changed modules (median of 200 draws) reach 66% of Mathlib for
   k = 10 and 94% for k = 50, and any change reaches the 1,901 problem modules. So a Mathlib bump
   replays most of Mathlib and all of Formal Conjectures; whole package versions carry over.
   Replays carry over only if Lean writes the same bytes for the same inputs; step 20 measures that.

### 3. Steps get modules from images assembled from records

Pod Security `restricted` allows `image` volumes and refuses `hostPath` (Kubernetes v1.36.0
`check_restrictedVolumes.go:94-109`); image volumes work under gVisor in every library run today and
are pulled before a step starts. A node-local store keyed by SHA-256 would need a CSI node plugin
(`csi` is allowed), a privileged component of our own: point 6. Copying the closure into each run's
volume costs 5 GB of network per run; a Hetzner volume attaches to one node (ADR 0024, decision 5);
a library inside the verifier image is what ADR 0008, decision 1 ruled out.

1. **Layout, open.** Either one image per package version, mounted side by side, or one image per
   environment that merges every package's modules into one tree, with one layer per package
   version so that environments still share layers. Each `LEAN_PATH` entry costs failed probes for
   every module after it (#173), so per-package images add probes and a merged tree removes them. The
   choice follows ADR 0029's measurement: the wall and CPU time of `import Mathlib` under gVisor with
   production flags, per-package paths in dependency order against one merged tree; ADR 0029 also
   says how Lake projects see their packages in a merged tree. The rest holds for both.
2. **Assembly.** The `Library images` workflow stops building. Given manifest SHA-256s, it checks
   that a sealed attestation under a signed head names each manifest, downloads each file by its
   SHA-256, checks it, writes deterministic layers (sorted paths, the manifest's modes, fixed owners
   and mtimes, a pinned compressor at a fixed level), and pushes, signs and attests the image with
   the manifests' SHA-256s as annotations. It runs no package code; a test fails when one set of
   manifests gives two digests. The hand-off pins the digest in stubbi/cloud.
3. **Admission, once per digest, as a Job.** An `admit` Job on a Lean node mounts the image
   read-only, runs only QED's code, and outputs the path, mode, size and SHA-256 of every file. The
   worker compares the list with its manifests: no extra, missing, linked or special file, each
   SHA-256 equal, no module root in two packages. It records the result per digest and verifier
   release. The worker mounts no library image, so its pod template does not change per digest
   (`worker.yaml:115-117` goes), and it learns environments from manifests. A step only mounts the
   digest; containerd checks layer digests on pull. Warming pulls images; at 64 MiB it keeps no page
   cache (#173), which ADR 0025 decision 2 settles.
4. **`LEAN_PATH`** is the toolchain's library, then the library's directories in dependency order,
   then the run's own libraries (docs/verification.md, "What the kernels load"). Projects link
   `.lake/packages/<name>` to the mounted package directories. Lake decides up to date by hash and
   reads mtimes only in `--old` mode (`Build/Common.lean:213-223`); step 18 checks that
   `lake --no-build build` passes on an assembled image. The `environment_image` of #168's key and
   ADR 0025's run key becomes the SHA-256 of the closure's manifests.
5. **Listing.** At the start of a run the worker looks up, for every module in the import closure of
   the run's own modules, toolchain modules included, the current `qed-modcheck` pass and an
   acceptance by each counted kernel of the run's profile. The attestation names the package run
   attestations those checks come from, per kernel, and the run lists when they cover its closure.
   Otherwise ADR 0021, decision 3 holds, and a later re-verification lists it once they do.
6. **At thousands of projects** images stop scaling at one stubbi/cloud pull request per digest and
   at node disk (480 GB holds about 30 Mathlib versions). A node-local store behind a CSI plugin
   then replaces them, with its own ADR and threat model.

### 4. Access from outside

- **API.** `GET /api/v1/packages/{name}` lists the versions QED built and their checks;
  `.../{manifest}` gives the manifest, with `?format=sha256sum` for a build directory or for Lake's
  cache; `.../closure` gives every dependency's manifest in build order; `.../lake-mappings` gives
  Lake's mappings. Files come from ADR 0025's `GET /api/v2/artifacts/{sha256}`, moved earlier: for
  a public object it answers with a short-lived pre-signed GET of that one object, since the bucket
  also holds private ones, so package bytes never pass through the app nodes. #168's lookups cover
  library modules. The MCP server gets the same operations.
- **OCI.** Each image is public, signed, and annotated with its manifests' SHA-256s.
- **Lake.** A system configuration (`~/.lake/config.toml` or `LAKE_CONFIG`) names a service of
  `kind = "s3"` with an `artifactEndpoint` and a `revisionEndpoint` (`Config/LakeConfig.lean`);
  Lake fetches `{artifactEndpoint}/{scope}/{hash}.art` and stores it under the extension the mapping
  names (`Config/Cache.lean:657-679`). A build fetches lazily (`Build/Common.lean:580-601`), checks
  only Lake's 64-bit hash (`Config/Cache.lean:553-559`), unpacks an `.ltar` a mapping points to
  (`Build/Module.lean:742-747`), and then runs the library's code while it elaborates the user's
  files. So files are downloaded, then checked, then built. `lake cache get <mappings> --scope`
  downloads every artifact at once (v4.33.1 `CLI/Main.lean:477-499`), for the root package; v4.36.0
  takes `--package` (`:543`). `lake cache add <mappings> <package>` (v4.33.1 `:668`; v4.36.0
  `--package`, `:744`) gives a dependency the mappings; without `--service`, nothing is fetched
  later. QED generates the mappings from the manifest, with Lake's hashes from `check:modules` and
  never an `.ltar`. Their input hashes come from the build's traces, which nothing checks; a wrong
  one could give a module another's outputs. So the user also checks the restored build directory
  by path (`LAKE_RESTORE_ARTIFACTS`, `Config/PackageConfig.lean:291-301`) before anything elaborates.
  The service is `name = "qed"`, `kind = "s3"`, `artifactEndpoint = "https://qedsquare.com/lake/a"`,
  `revisionEndpoint = "https://qedsquare.com/lake/r"`:

  ```
  q=https://qedsquare.com/api/v1/packages/mathlib/<manifest>
  curl -fL -o mathlib.jsonl "$q/lake-mappings"
  curl -fL -o sums "$q?format=sha256sum&layout=lake-cache"  # mathlib.jsonl, artifacts/<hash>.<ext>
  grep ' mathlib.jsonl$' sums | sha256sum -c -
  lake cache get mathlib.jsonl --service=qed --scope=qed/<manifest>   # v4.36.0: --package mathlib
  grep -v ' mathlib.jsonl$' sums | (cd "$(lake env printenv LAKE_CACHE_DIR)" && sha256sum -c -)
  lake cache add mathlib.jsonl mathlib                                # v4.36.0: --package mathlib
  LAKE_RESTORE_ARTIFACTS=true lake build Mathlib
  curl -fL "$q?format=sha256sum&layout=build" | (cd .lake/packages/mathlib && sha256sum -c -)
  lake build
  ```
- **What Lake needs.** Without its cache, a module counts as built when its `.trace` holds the input
  hash Lake computes and its outputs exist (`checkHashUpToDate'`, `Build/Common.lean:213-223`): the
  `.olean` parts, the IR parts of a module-system file, `.ilean` and `.c`
  (`ModuleOutputDescrs.resolve`, `Build/Module.lean:707-727`). Lake reads a `.hash` file beside each
  output and writes one when it is missing (`fetchFileHash`, `Build/Common.lean:401-409`), which a
  read-only mount refuses; assembly writes them from the Lake hashes `check:modules` computed.
  Through its cache Lake needs the mapping and the artifacts. Step 22 checks that Lake
  computes the same input hashes at another path.
- **Checking.** The manifest's SHA-256 is in the build run's attestation under a signed head
  (`GET /api/v1/verifications/{id}`, `GET /api/v1/log/head`); each file passes `sha256sum -c`; each
  module record names the steps that checked it, whose commands can be run again on the downloaded
  closure. `.c`, `.ilean` and traces are served as the build wrote them and say so.

### 5. The old path ends

- **ADR 0019's builds.** The workflow assembles (step 17) and no longer builds. The pins stay in
  `deploy/environments/<id>/`; `build.sh` and `fetch.sh` move into the package run. ADR 0008,
  sections 2, 3 and 5, and ADR 0019 are amended then. The last source-built image serves until
  step 21 and is compared byte for byte with the registry's files in step 20.
- **ADR 0020, #152.** Stays a benchmark-only departure. No package version comes from its image,
  and its challenge records name its image in their key. Its image leaves the cluster at step 21.
- **#158.** Superseded by records keyed by content and named per kernel in each run's attestation.
  It is closed with step 19.

## What a run takes as given

Amends ADR 0021, "What the run takes as given", at step 19. A listing in a registry environment
means each constant of the run's closure had its type and value checked by every counted kernel,
except constants marked unsafe or partial, which both replays skip (v4.33.1
`src/Lean/Replay.lean:179-181`). Still taken as given:

- environment extension entries (instances, simp sets, attributes) and IR, which no kernel checks;
- Lean's reader of compiled files, which does not validate them (ADR 0005, Consequences). A file
  crafted against it controls the process that reads it, a kernel's included. It already read every
  run's own modules; it now reads files any package build wrote;
- the kernels and `qed-modcheck`, by their SHA-256;
- the link from each module's source to its bytes, which rests on QED's sandboxed build;
- the toolchain release's files as bytes, pinned by checksum; their modules are replayed too.

The trusted side reads more than `docs/verification.md` (lines 18 to 25) allows today: hash lists
that `seal:hash` and `admit` compute in pods that run only QED's code on read-only files, and the
imports and Lake hashes `qed-modcheck` reports. Steps 13, 14 and 18 amend that section, each with
the bounds the trusted side applies.

## Order of work

ADR 0025's items 1 to 5 stay first. This list replaces its item 6, moves its item 7 (step timings)
before library work and `/api/v2/artifacts` (its item 12) to step 16, and amends its items 8 and 11
at step 21. ADR 0027 also answers its item 8. One pull request per step; steps on the trust
boundary or in stubbi/cloud's policies get a second reviewer.

| # | Change | Needs | Done when |
| --- | --- | --- | --- |
| 1 | #167, wait for room | | merged |
| 2 | #169, steps as a graph (ADR 0024) | 1 | merged |
| 3 | #168, module records (ADR 0023) | | merged |
| 4 | ADR 0026, one import per kernel step | | a batch of 50 modules replays in one import |
| 5 | ADR 0025 decision 1, step timings | 1, 2 | every step records pod wait, copies, CPU time, peak memory |
| 6 | ADR 0027 (#173); stubbi/cloud `install-gvisor.sh`, shared by every gVisor node | 5 | build and export step times before and after |
| 7 | ADR 0029, library layout under gVisor | 6 | the measurement of decision 3, point 1, and the layout chosen |
| 8 | stubbi/cloud: `qed-library` namespace, quota, RBAC, egress (`fetch:*`, `collect`), the policy binding; classes `qed-library`, `qed-step`; `scripts/qed-policies.json`; guarantee rows 48, 53 | | policy tests cover both classes and the namespace; nothing uses them yet |
| 9 | Executor: library Jobs in `qed-library` with their class and resources | 1, 8 | a fake-cluster test places a library Job there |
| 10 | Executor: user steps on `qed-step` (`worker.yaml:92`) | 8 | user Jobs carry `qed-step`; corpus pairs pass |
| 11 | Library runs: restart after preemption or no room, exempt from #167's limits and the reaper; checkpoints | 9 | fake-cluster tests: a preempted step restarts on its volume, no attempt used; a lost volume resumes from the checkpoint |
| 12 | Lease gate and class `B` (`worker.yaml:103`); queue metrics by class, `kind` on `qed_runs_total`; stubbi/cloud alerts | 5, 9 | no library lease while a user job waits; `vmalert-tool` tests for the four rules and `QedLibraryStuck` |
| 13 | Parts check, `qed.module-key/v2`, records with parts and checks; `check:modules` outputs | 3 | corpus attacks on parts refused; keys recomputed from an attestation |
| 14 | Package run: fetch, stage, build, `seal:hash`, `seal:upload` (Hetzner checksum test); migration for kind `package` | 2, 11, 12, 13 | Batteries built and uploaded in `qed-library`; one preemption measured |
| 15 | stubbi/cloud: artifacts bucket backup and restore drill (owner: credentials, retention) | | the drill restores, checks digests, and alerts on failure |
| 16 | Replay batches with splitting; toolchain records; `/api/v1/packages`, `/api/v2/artifacts` | 4, 14 | Batteries and the v4.33.1 toolchain accepted; `n10` to `n19` inside a package refused; a script rebuilds Batteries' tree from downloads |
| 17 | `Library images` assembles in the chosen layout | 7, 16 | one set of manifests gives one digest; no package code runs |
| 18 | `admit` Job and record per digest; environments from manifests; `LEAN_PATH`; stubbi/cloud `image-volumes.yaml`, `warm.yaml:102`, `worker.yaml:115-117` | 17 | corpus pairs in a Batteries environment give the core environment's verdicts |
| 19 | Listing from the checks named in the attestation; ADR 0021 amended; #158 closed | 16, 18 | a Batteries pair lists; one whose closure has an unchecked module does not |
| 20 | `fetch:js`, `build:js`; Mathlib and Formal Conjectures at the pins of `v4.33.1-fc-9097e2f9` | 6, 15, 16 | hours, cost, seal and upload time, preemptions, user p95 pod wait; files compared with ADR 0019's image |
| 21 | `v4.33.1-fc-9097e2f9` from registry images; ADR 0019 and #152 images withdrawn; guarantee row 76; ADR 0025 items 8, 11 | 18, 19, 20 | the 92-pair batch lists its passing theorems; build steps no slower than 59 s median |
| 22 | Lake endpoints and mappings, `?format=sha256sum` | 16, 20 | a new project importing Mathlib builds no Mathlib module on v4.33.1 and v4.36.0 after the check |
| 23 | Library declarations listed: batched exports, pages, sitemaps | 20, 21 | every count of Mathlib theorems on the site comes from a query |
| 24 | Retire ADR 0019's build path | 21 | the workflow has no build job |

## Consequences

- Library runs list, within "What a run takes as given". After step 21 no library module comes
  from outside QED, and ADR 0005, decision 2 holds without a departure.
- Each Mathlib and Formal Conjectures version: 10 to 36 h of an idle pool, €2 to €6, 10 GB stored.
- Effect on other apps: package files never pass through the app nodes; the worker reads hash
  lists, manifests and about 12,700 records a version, and mounts no library. Only QED pods can be
  preempted. `install-gvisor.sh` (step 6) is shared, and ADR 0027 limits its change to Lean nodes.
- stubbi/cloud gains a namespace, two PriorityClasses, weaker rows 48 and 53, alerts, a bucket
  backup, and one image pull request per digest.

## Not decided here

- Reusing a build across package versions through Lake's incremental build.
- Library records for v4.36, whose counted kernels read exports.
- The node-local store of decision 3, point 6.
- Which packages beyond the current environments' closures QED builds, and in what order.
