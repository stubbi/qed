# 0031: Delivering library modules to steps and to users

Status: proposed, 7 Dec 2026. Delivers the files ADR 0028 records and ADR 0030's runs build. Amends
ADR 0008, section 3 (the worker's library mounts) and ADR 0025, items 8 and 11 of its order of
work, which assume one library image per environment. Builds on ADR 0025 (decisions 2 and 6),
ADR 0027 (#173) and the one-library-directory ADR (branch `perf/one-search-path`). The order of work
is #175.

## Context

- **Image volumes.** Every step of a run in a library environment mounts the library image
  read-only, and so does the worker (ADR 0008, section 3). Pod Security `restricted` allows `image`
  volumes and refuses `hostPath` (Kubernetes v1.36.0 `check_restrictedVolumes.go:94-109`). The admission policy in
  `qed-verify` admits only the library digests listed in its parameter (stubbi/cloud
  `deploy/apps/qed/verify.yaml:33-34, 135-143`).
- **Lookups.** Lean finds a module in the first search-path entry that holds a directory `<Root>`
  or a file `<Root>.olean` (v4.33.1 `src/Lean/Util/Path.lean:61-65`). `import Mathlib` makes 269,316
  failed `statx` probes, 32 per module, each a trap into gVisor (#173).
- **Page cache.** A read under gVisor fills the node's page cache, and the pages outlive the
  sandbox. `qed-library-warm` reads the library at a 64 MiB limit, which keeps almost none of it: an
  import after warming still read 507 of 533 MiB from disk; at 2 GiB it read nothing (#173).
- **Lake's cache** at v4.33.1 and v4.36.0 fetches `{artifactEndpoint}/{scope}/{hash}.art`
  (`src/lake/Lake/Config/Cache.lean:657-662`) and checks it only against a 64-bit hash
  (`Build/Trace.lean:100-101`, `Config/Cache.lean:553-559`), which its help calls not
  cryptographically secure (`CLI/Help.lean:481`).

## Decision

### 1. Images are assembled from records

The `Library images` workflow stops building. Given manifest SHA-256s, it checks that a sealed
attestation under a signed head names each manifest, downloads each file by its SHA-256 and checks
it, writes the `.hash` files from the manifest, and writes deterministic layers: sorted paths, the
manifest's modes, fixed owners and mtimes, a pinned compressor at a fixed level. It pushes, signs
and attests the image with the manifests' SHA-256s as annotations, and runs no package code. One set
of manifests gives one digest; a test fails when it does not.

### 2. Layout, open

Either one image per package version, mounted side by side with one search-path entry each, or one
image per environment whose modules form one directory, with one layer per package version so that
environments still share layers. Each search-path entry costs failed probes for the modules after
it, so per-package entries add probes and one directory removes them. The one-library-directory
ADR decides from the wall and CPU time of `import Mathlib` under gVisor with production flags, both
ways, and says how Lake projects see their packages in one directory. The rest of this ADR holds
for both.

### 3. Admission, once per digest

A digest becomes usable in three moves. stubbi/cloud adds it to the admitted list, and to
`qed-library-warm`. An `admit` Job in `qed-library` mounts the image read-only, runs only QED's
code, and outputs each file's path, mode, size and SHA-256 in pages (ADR 0028, section 6). The
library worker compares the list with the manifests in its database (no extra, missing, linked or
special file; each SHA-256 equal; no module root in two packages) and records the result per digest
and verifier release. A step only mounts the digest, and containerd checks layer digests on pull.

The worker mounts no library image any more: it learns environments from manifests, so its pod
template does not change per digest (ADR 0008, section 3 is amended).

### 4. What a step sees

`LEAN_PATH` is the toolchain's library, then the library's directories in dependency order (or its
one directory), then the run's own libraries (docs/verification.md, "What the kernels load").
Projects link `.lake/packages/<name>` to the mounted packages. Lake counts a module built when its
`.trace` holds the input hash Lake computes and its outputs exist: for a module-system file all
five parts, `.ilean` and `.c` (`src/lake/Lake/Build/Module.lean:812-823, 1068-1078`), with a
`.hash` beside each, which Lake would otherwise write into the read-only mount
(`Build/Common.lean:401-409`). Lake decides up to date by hash and reads mtimes only with `--old`
(`Build/Common.lean:213-223`), so fixed mtimes keep a package built. A module a kernel rejected
stays in the image so that its package stays whole for Lake; ADR 0028, section 4 keeps runs that
import it from listing. `environment_image` in #168's key and ADR 0025's run key becomes the
SHA-256 of the closure's manifests.

### 5. Page cache

`qed-library-warm` keeps pulling each admitted image onto each Lean node; at 64 MiB it warms no page
cache, and no statement relies on it doing so. If ADR 0025, decision 2 shows that steps wait for
reads, the warm-up is a `qed-library` Job per node and digest that reads every module part once and
exits: its pages outlive it, it holds no memory afterwards, and ADR 0030's lease gate and class
apply to it.

### 6. For people and agents

- **API and MCP.** `GET /api/v1/packages/{name}` lists the versions QED built and their checks;
  `.../{manifest}` gives the manifest, with `?format=sha256sum` for a build directory (without
  `.trace`, which Lake writes on restore) or for Lake's cache directory; `.../closure` gives every
  dependency's manifest in build order; `.../lake-mappings` gives Lake's mappings. Files come from
  `GET /api/v2/artifacts/{sha256}` (ADR 0025, decision 6, moved earlier), which answers for a public
  object with a short-lived pre-signed GET of that one object, since the bucket also holds private
  ones; package bytes never pass through the app nodes. The MCP server gets the same operations.
- **Images** are public, signed, and annotated with their manifests' SHA-256s.
- **Lake.** QED serves mappings and artifacts as a service of `kind = "s3"`
  (`Config/LakeConfig.lean`). The mappings come from the manifest, with Lake hashes from
  `qed-modcheck` and no `.ltar`, which Lake would unpack (`Build/Module.lean:742-747`); their input
  hashes come from the build's traces, which nothing checks, so a wrong one could give one module
  another's outputs. Lake runs library code once it elaborates. So, for each package of the
  closure, the user downloads the mappings and artifacts at once (`lake cache get <mappings>
  --scope`, v4.33.1 `CLI/Main.lean:477-499`; `--package` on v4.36.0), checks every SHA-256, adds
  the mappings without a service (`lake cache add`), restores with `lake build --no-build`, which
  fails instead of compiling (`Build/Common.lean:314-318`), and checks the restored build
  directories by path before anything elaborates.
- **Checking.** The manifest's SHA-256 is in a package run's attestation under a signed head; each
  file passes `sha256sum -c`; each module record names the steps that checked it, whose commands
  can be run again on the downloaded closure. `.c`, `.ilean`, traces and `js` files are served as
  the build wrote them, and say so.

## Open questions

- **Layout.** Section 2, decided by the one-library-directory ADR's measurement.
- **Lake input hashes.** Whether Lake computes the same input hashes in a user's workspace at
  another path, which decides whether the mappings serve users at all.
- **Scale.** Past one stubbi/cloud pull request per digest and 480 GB of node disk (about 30
  Mathlib versions), a node-local store behind a CSI node plugin (`csi` volumes are allowed) would
  replace images. It is a privileged component of QED's own and needs its own ADR.

## Consequences

- The worker's library mounts end, and the guarantee on `qed-library-warm` (stubbi/cloud
  `docs/guarantees.md`, line 76) changes with the images it pulls.
- Every new package version or environment costs one stubbi/cloud pull request per digest.
- People and agents get verified compiled Mathlib with evidence they can check with standard tools.
