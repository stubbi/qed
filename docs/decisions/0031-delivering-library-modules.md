# 0031: Delivering library modules to steps and to users

Status: proposed, 7 Dec 2026. Delivers the files ADR 0028 records and ADR 0030's runs build. Takes
ADR 0032's layout (#178) for registry environments. Amends ADR 0008, section 3 (the worker's
library mounts) and ADR 0025, items 8 and 11 of its order of work, which assume today's library
image. Builds on ADR 0025 (decisions 2 and 6) and ADR 0027 (#173). The order of work is #175.

## Context

- **Image volumes.** Every step of a run in a library environment mounts the library image
  read-only, and so does the worker (ADR 0008, section 3). Pod Security `restricted` allows `image`
  volumes and refuses `hostPath` (Kubernetes v1.36.0 `check_restrictedVolumes.go:94-109`). The
  admission policy in `qed-verify` admits only the library digests listed in its parameter
  (stubbi/cloud `deploy/apps/qed/verify.yaml:33-34, 135-143`), and `qed-library-warm` proves each
  mount by reading `library.json` (`warm.yaml:102`).
- **Lookups.** Lean finds a module in the first search-path entry that holds a directory `<Root>`
  or a file `<Root>.olean` (v4.33.1 `src/Lean/Util/Path.lean:61-65`). ADR 0032 measured
  `import Mathlib` under gVisor: 269,316 failed `statx` calls with one directory per package, 7,232
  with one directory for the whole library placed first.
- **Page cache.** A read under gVisor fills the node's page cache, and the pages outlive the
  sandbox. Under a 64 MiB limit the reader's cgroup reclaims its own pages as it reads, so
  `qed-library-warm` leaves almost nothing cached; under 2 GiB it left the whole closure (ADR 0027).
- **Lake's cache** at v4.33.1 and v4.36.0 checks a download only against a 64-bit hash
  (`src/lake/Lake/Build/Trace.lean:100-101`, `Config/Cache.lean:553-559`). v4.33.1's
  `lake cache get <mappings>` writes the mappings into the root package's scope (`CLI/Main.lean:497`)
  before it downloads (`:499`), and refuses `--mappings-only` with a file (`:478-479`).

## Decision

### 1. One image per environment, assembled from records

A registry environment is one image holding its whole closure in one layer, as ADR 0032 decides for
today's recipe:

- each package version under `packages/<name>/`, at the paths its manifest names, with its Lake
  `.hash` files written from the manifest and its `.lake/packages/<dependency>` links, each a
  relative symbolic link to that dependency's directory, as the manifest names it;
- `lib/lean/`, one directory with every module file of the library, each a hard link to the file in
  its package directory, so each file is stored once (ADR 0032, decision 1);
- `environment.json`: the environment id, its manifests' SHA-256s and the library directory. It
  takes the place of `library.json`, and `qed-library-warm` reads it.

The `Library images` workflow stops building. Given the manifests, it checks that a sealed
attestation under a signed head names each, downloads each file by its SHA-256 and checks it, and
writes the layer deterministically: sorted paths, the manifest's modes, fixed owners and mtimes, a
pinned compressor at a fixed level. It pushes, signs and attests the image with the manifests'
SHA-256s as annotations, and runs no package code. One set of manifests gives one digest; a test
fails when it does not. Environments share no layers; "Open questions" says when that matters.

### 2. Admission, once per digest

1. **Roots.** Before any step mounts an environment, the worker checks that the module roots of all
   its manifests, the toolchain's included, are disjoint. Otherwise Lean would load a root from
   whichever directory comes first, and the accepted record could be another package's. ADR 0032's
   check of one directory per root (decision 3) then reads `lib/lean`.
2. **Files.** stubbi/cloud adds the digest to the admitted list and to `qed-library-warm`. An `admit`
   Job in `qed-library` mounts the image read-only, runs only QED's code, and outputs each name's
   path, type, mode, size, SHA-256, inode and link target, in pages (ADR 0028, section 6). The
   library worker derives the expected listing from the manifests: their files, the `lib/lean`
   names of the same inodes, the `.hash` files with the Lake hashes the manifests hold, the links the
   manifests name, and `environment.json`. Any other name, or any difference, refuses the digest.
   The result is recorded per digest and verifier release.
3. **The worker** mounts no library image any more: it learns environments from manifests, and its
   pod template does not change per digest (ADR 0008, section 3 is amended). Its
   `QED_ENVIRONMENT_IMAGES` stays the admitted list. Guarantee line 55 of stubbi/cloud
   `docs/guarantees.md`, which describes the worker's mounts, changes, and so do the tests that
   compare the worker's list and `qed-library-warm`'s mounts with the admitted list
   (`qed.test.mjs:731, 1481`).

### 3. What a step sees

`LEAN_PATH` is `lib/lean`, then the toolchain's library, then the packages a project links, then the
run's own libraries (ADR 0032, decision 2). Projects link `.lake/packages/<name>` to
`packages/<name>/`. Lake counts a module built when its `.trace` holds the input hash Lake computes
and its outputs exist: for a module-system file all five parts, `.ilean` and `.c`
(`src/lake/Lake/Build/Module.lean:812-823, 1068-1078`), with a `.hash` beside each, which Lake
would otherwise write into the read-only mount (`Build/Common.lean:401-409`). Lake decides up to
date by hash and reads mtimes only with `--old` (`Build/Common.lean:213-223`), so fixed mtimes keep
a package built. A module a kernel rejected stays in the image so that its package stays whole for
Lake; ADR 0028, section 4 keeps runs that import it from listing. `environment_image` in #168's
key and ADR 0025's run key becomes the SHA-256 of the closure's manifests.

### 4. Page cache

`qed-library-warm` keeps pulling each admitted image onto each Lean node; at 64 MiB it warms no page
cache, and nothing relies on it doing so. If ADR 0025, decision 2 shows that steps wait for reads,
the warm-up is a `qed-library` Job per node and digest, with a memory limit at least the size of
what it reads, that reads every module part once and exits. Its pages outlive it, it holds no
memory afterwards, and ADR 0030's lease gate and class apply to it.

### 5. For people and agents

- **API and MCP.** `GET /api/v1/packages/{name}` lists the versions QED built and their checks;
  `.../{manifest}` gives the manifest, with `?format=sha256sum` for a build directory (without
  `.trace`, which Lake writes on restore) or for Lake's cache directory; `.../closure` gives every
  dependency's manifest in build order; `.../lake-mappings` gives Lake's mappings, generated from
  the manifest with no `.ltar`. Files come from `GET /api/v2/artifacts/{sha256}` (ADR 0025,
  decision 6, moved earlier), which answers for a public object with a short-lived pre-signed GET
  of that one object; package bytes never pass through the app nodes. The MCP server gets the same.
- **Images** are public, signed, and annotated with their manifests' SHA-256s.
- **Lake.** The mappings' input hashes come from the build's traces, which nothing checks, and Lake
  runs library code once it elaborates. So, for each package of the closure, the user downloads
  every artifact by its SHA-256 from `/api/v2/artifacts` into Lake's cache directory under the
  name the list gives, checks each with `sha256sum -c`, and only then adds the mappings, without a
  service (`lake cache add`). A Lake build before that finds no mappings and restores nothing.
  Then `lake build --no-build`, which fails instead of compiling (`Build/Common.lean:314-318`),
  restores the packages, the user checks the restored build directories by path, and builds.
- **Checking.** The manifest's SHA-256 is in a package run's attestation under a signed head; each
  file passes `sha256sum -c`; each module record names the steps that checked it, whose commands
  can be run again on the downloaded closure. `.c`, `.ilean`, traces and `js` files are served as
  the build wrote them, and say so.

## Open questions

- **Lake input hashes.** Whether Lake computes the same input hashes in a user's workspace at
  another path, which decides whether the mappings serve users at all.
- **Scale.** One layer per environment stores a package version once per environment on each node.
  Past about 30 Mathlib environments on a node's 480 GB, or one stubbi/cloud pull request per digest,
  a node-local store behind a CSI node plugin (`csi` volumes are allowed) would replace images. It
  is a privileged component of QED's own and needs its own ADR.

## Consequences

- The worker's library mounts end; guarantee line 55 and its tests change with them.
- Every new environment costs one stubbi/cloud pull request for its digest.
- People and agents get verified compiled Mathlib with evidence they can check with standard tools.
