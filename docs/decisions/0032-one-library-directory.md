# 0032: A library is one directory on LEAN_PATH

Status: proposed, 7 Dec 2026. Takes effect when the library image is rebuilt from this recipe and
stubbi/cloud pins the new digest. Measured with the harness in `scripts/bench/gvisor-imports`
(#173). Amends ADR 0005, decision 3 (the order of `LEAN_PATH`). Bears on #172 (ADR 0028), layout.

## Context

Lean v4.33.1 finds a module's file by its root alone. `SearchPath.findWithExt`
(`src/Lean/Util/Path.lean:61-65`) takes the first `LEAN_PATH` directory that has a directory
`<root>` or a file `<root>.olean`, with one `statx` call for each test, and returns the module's
path in it without checking that the file exists. `findOLean` (`Path.lean:117`) calls it once for
each module's `.olean` and once more for its IR (`Environment.lean:2079,2094`), and nothing caches
the answer. A module therefore costs two failed calls for every directory before the one with its
root, twice.

The worker's `LEAN_PATH` for `v4.33.1-fc-9097e2f9` is the toolchain's `lib/lean`, then the
library's nine directories in Lake's order, with Mathlib's eighth. Lean appends the toolchain's
directory after `LEAN_PATH` (`initSearchPath`, `Path.lean:108-110`). Under gVisor each call is a trap into
the Sentry (ADR 0027).

Lean v4.36.0 caches the directory of each root per search path (`oleanRootCacheRef`,
`Path.lean:120-149` of that release), so there a directory costs two calls per root, not per
module. QED's library environment runs v4.33.1.

## Measurements

With the harness of `scripts/bench/gvisor-imports` (README.md there has the commands): runsc
20261012.0 with production's flags (`shared`) or `--file-access-mounts=exclusive` (ADR 0027), the
library read-only at `/opt/env/<id>` as the image volume mounts it, on a 2 vCPU VM that other
agents shared. The layouts are `LEAN_PATH` orders over the pinned image's files; `c` and `d` add
the merged directory (hard links) or a directory of symbolic links next to the packages'.

**Calls, counted natively with `strace -f`** (`trace.py`). They do not depend on load and are the
primary result.

| Layout | `LEAN_PATH` | `statx` | failed | failed, toolchain roots | `openat` | All |
| --- | --- | --- | --- | --- | --- | --- |
| `a` | toolchain, the nine directories in Lake's order (today) | 311,309 | 269,316 | 0 | 52,518 | 363,827 |
| `a-tlast` | the nine, toolchain | 341,637 | 299,644 | 65,088 | 52,518 | 394,155 |
| `b` | toolchain, the nine by size | 81,077 | 39,084 | 0 | 52,518 | 133,595 |
| `b-tsecond` | Mathlib's, toolchain, the other eight by size | 55,061 | 13,068 | 7,232 | 52,518 | 107,579 |
| `c`, `d` | toolchain, one directory | 76,753 | 34,760 | 0 | 52,518 | 129,271 |
| `c-tlast`, `d-tlast` | one directory, toolchain (this decision) | 49,225 | 7,232 | 7,232 | 52,518 | 101,743 |

That is `import Mathlib`: 10,498 modules, 1,808 of them the toolchain's, with 52,490 module maps
in every layout. For `import Mathlib.Algebra.Ring.Basic` (1,540 modules, 1,203 the toolchain's):
20,205 calls in layout `a`, 15,237 in `c` and 18,701 in `c-tlast`. Lean makes no `readlink` call
in layout `d`: `statx` follows the links.

**Time under runsc.** CPU time is the sandbox cgroup's (application, Sentry and gofer). Runs of all
layouts were interleaved; the load average was between 2.4 and 8.4.

| Cell | Runs | CPU s, min / median / max | Wall s, min / median / max |
| --- | --- | --- | --- |
| lookups of `import Mathlib`, native, `a` | 5 | 0.36 / 0.59 / 0.77 | 0.38 / 1.07 / 2.06 |
| same, native, `c-tlast` | 5 | 0.17 / 0.18 / 0.19 | 0.19 / 0.21 / 0.28 |
| same, `shared`, `a` | 13 | 9.37 / 18.44 / 21.91 | 5.63 / 20.54 / 46.31 |
| same, `shared`, `c` | 5 | 8.15 / 10.27 / 11.42 | 8.82 / 13.18 / 15.88 |
| same, `shared`, `c-tlast` | 13 | 4.29 / 8.46 / 11.04 | 3.01 / 11.07 / 21.55 |
| same, `shared`, `d-tlast` | 5 | 4.86 / 8.97 / 10.84 | 3.15 / 10.03 / 14.65 |
| same, `exclusive`, `a` | 13 | 5.35 / 16.97 / 19.53 | 3.33 / 20.86 / 39.34 |
| same, `exclusive`, `c-tlast` | 13 | 3.40 / 9.20 / 9.85 | 2.51 / 11.21 / 18.41 |
| `import Mathlib.Algebra.Ring.Basic`, `shared`, `a` | 13 | 2.81 / 4.06 / 5.71 | 2.43 / 6.02 / 11.39 |
| same, `shared`, `c-tlast` | 13 | 2.62 / 3.76 / 4.39 | 2.14 / 5.60 / 8.96 |

In the eight rounds that ran `a` and `c-tlast` side by side, `c-tlast` over `a`, per round
(min / median / max):

| | CPU | Wall |
| --- | --- | --- |
| lookups of `import Mathlib`, `shared` | 0.39 / 0.48 / 0.68 | 0.30 / 0.48 / 1.09 |
| lookups of `import Mathlib`, `exclusive` | 0.21 / 0.53 / 0.74 | 0.10 / 0.47 / 1.00 |
| `import Mathlib.Algebra.Ring.Basic`, `shared` | 0.69 / 0.84 / 0.98 | 0.43 / 0.71 / 1.09 |

The lookups of a whole Mathlib import take about half the CPU in the sandbox with one library
directory first. The Ring import gains less: most of its modules are the toolchain's. Symbolic
links (`d-tlast`) cost about what hard links do. The VM's open-file limit keeps the whole
`import Mathlib` from being mapped under runsc (ADR 0027), so the lookups stand in for it.

## Proof that resolution does not change

1. Lean resolves a module name by its root: the first directory on the search path with
   `<root>/` or `<root>.olean` gives the path, `.olean.server`, `.olean.private`, `.ir.sig` and
   `.ir` are derived from that path (`Environment.lean:2079-2105`), and the search does not go on
   when the file is missing there. v4.36.0 does the same and caches the directory per root.
2. So if a root is in exactly one directory of the search path, every order of the search path
   resolves its names to the same files.
3. The environment's own directories: the recipe refuses a root that two package directories have,
   or that the toolchain's `lib/lean` has (`deploy/environments/merge-libraries.sh`), and the worker
   refuses to load an environment whose directories, the toolchain's included, share a root
   (`Environment::check_one_dir_per_root`, called when a library image or an environment file is
   loaded). The root scan refuses symbolic links at module root entries. The current image's nine
   directories have eleven roots and no root twice; the toolchain's eight roots are none of them
   (measured).
4. The run's directories come after all of the environment's. The existing guards keep their roots
   apart from the environment's and from each other: a run module under any root of the
   environment's directories, a declared root or `Init`, `Std`, `Lean`, `Lake` faults the run, and
   so does a root two of the run's libraries share or `QedRoot` (`libraries::run_modules`,
   ADR 0005 decision 3, ADR 0021, ADR 0022).
5. The environment's packages a project links (`env_libs`) come after the library and the
   toolchain and repeat roots of `lib/lean`. `lib/lean` answers first, with the same file: its
   entries are hard links of the packages' entries (the recipe checks that no file in it has one
   link only).
6. Merging changes the path and keeps the file. A module name maps to the same inode, so the same
   bytes, as before. Nothing QED runs names a module from an environment path through `realpath`
   (ADR 0022), and a hard link is not a symbolic link, so the names do not change either.

So with each root in one directory, putting the library in one directory and moving it before the
toolchain changes no file that any module name resolves to.

## Decision

1. **One directory.** The library recipe hard-links every entry of the library's directories, in
   Lake's order, into `lib/lean` of the environment root (`merge-libraries.sh`, run by
   `build.sh`), and `library.json` names `lib/lean` alone. The packages keep their own
   directories: a project that links an environment package builds against them with Lake as
   before. The image holds each file once: BuildKit's `COPY` keeps hard links within one copy
   (fsutil's inode map), and a layer stores the second name as a link.
2. **The library first when there is one library directory.** `Environment::lean_path` is the
   library, the toolchain's `lib/lean`, the linked packages, then the run's libraries. A library
   closure has more of the library's modules than of the toolchain's: 8,690 against 1,808 for
   `import Mathlib`. Images with multiple library directories retain the toolchain-first order and
   Lake's order of library directories.
3. **One directory per root, checked.** The worker refuses an environment in which a root is in
   two of its directories (item 3 of the proof). `the_library_comes_first_then_the_toolchain_then_the_run`,
   `multiple_library_directories_keep_the_toolchain_first`, `a_module_root_is_in_one_library_directory`,
   the library image test in `config.rs` and `OneLibraryDirectoryTests` fail when either order, the
   check or the merge is lost, and when the recipe writes more than one library directory again.

## Consequences

- **Lean's calls.** For `import Mathlib`, 101,743 calls instead of 363,827: 49,225 `statx` instead
  of 311,309, and 7,232 failed instead of 269,316. The 52,518 `openat` calls and 52,490 module maps
  stay. These counts do not depend on the machine.
- **Time under gVisor.** On the shared VM the lookups of `import Mathlib` took about half the CPU
  in the sandbox, in each of eight paired rounds between 0.39 and 0.68 of today's. The production
  effect is to be read from the wall time of comparable build and export steps in their
  attestations, before and after the new image is pinned. The Kubernetes executor does not record
  CPU time in attestations; use sandbox cgroup CPU measurements separately if available.
- **The toolchain's place.** With the library first, each toolchain module costs four failed calls
  (7,232 for `import Mathlib`'s 1,808 toolchain modules); with the toolchain first, each library
  module does (34,760 for its 8,690). A closure that is mostly the toolchain's pays the other way:
  `import Mathlib.Algebra.Ring.Basic`, 1,203 toolchain and 337 library modules, makes 3,464 more
  `statx` calls with the library first. QED's library steps import Formal Conjectures statements,
  which import Mathlib.
- **Until the new image is pinned** today's nine-directory image keeps the same order and lookup
  count. The library image build and the worker release can proceed independently. If the new image
  is pinned first, the old worker uses layout `c` until the new worker is deployed.
- **The image.** Each file gets a second name and no second copy; the layer gains one link entry per
  file. This has not yet been verified on an image built by the full source build in the
  `Library images` workflow. Before pinning that image, check its size, its merged directory and
  hard links, and build a project linking its read-only packages. Confirm that a repeat
  `lake --no-build build` succeeds.
- **Symbolic links instead of hard links** (`lib/roots`, layout `d`) give the same calls; Lean's
  `statx` follows the link, and the Sentry resolves it. They are not used: ADR 0022's module lookup
  assumes no linked module directory. The worker's root scan refuses symbolic links at module
  root entries, rather than overlooking linked roots. The recipe refuses links in the merged tree.
  A project can still link a whole Lake package directory.
- **For #172 (ADR 0028).** One image per package version, mounted side by side, puts one directory
  per package on `LEAN_PATH`. With Lean v4.33.1 each directory costs two failed `statx` calls for
  every module whose root comes later, twice: Lake's nine directories cost 269,316 failed calls for
  `import Mathlib`, one merged directory 7,232. So for v4.33.1 environments that design has to
  assemble one merged tree per environment. Disjoint roots make that cheap: a layer per package
  version can hold its modules under `lib/lean/<root>`, the union of the layers is one directory,
  and a check like `check_one_dir_per_root` refuses two layers with one root. A Lake project that
  links a package reads the package's own directory; how an assembled image provides it is #172's
  to decide, and links at module root entries would be refused as described above. From Lean
  v4.36.0 a directory costs two calls per root and process (`oleanRootCacheRef`), so side-by-side
  mounts cost little there.
