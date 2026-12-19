# Package registry identities

This is the first held domain code for the dependency registry in proposed ADR 0028.
It does not add a package database, verification job, source fetch, artifact publication,
lookup route, delivery grant, build or verdict. The existing module registry and verifier
do not read it.

The build descriptor uses `qed.package-build/v2`. It binds the QED canonical repository
key (for example `github.com/example/b`), immutable Git commit, package subdirectory,
source tree, toolchain and build profile manifest digests, platform, ordered dependency
edges and ordered declared inputs. A dependency edge pins both its build key and the
selected output manifest digest. The same input key may produce more than one manifest.
Changing the selected dependency manifest changes its dependent's key.

Build keys do not contain visibility or requester identity. The separate scoped key
names a lookup within the public scope or one owner scope. This type does not establish
entitlement, disclose private hits or authorize a read. No private delivery is implemented.

The `qed.package-version/v2` descriptor repeats and checks its build identity. It names a
layout version, sorted module roots, sorted regular files and sorted module records.
Each file records its path, mode, byte length, SHA-256, role and an explicit optional
Lake hash. A present Lake hash uses sixteen lowercase hex digits; a qualified Lake adapter
must establish its on-disk form before delivery. Module records identify one ordinary
part or all five module-system parts, and list the selected parts of their ordered imports.
Local imports must match the listed bytes and have no cycle. A module key includes its
toolchain manifest and closure graph digest. The actual source tree, external dependency
parts and complete import view must still be checked against their sealed manifests.
This descriptor cannot establish those checks from a digest string.

All here are identity descriptors for an initial pure Lean profile. The validator
refuses unsupported structures, duplicate or overlapping regular file paths, incomplete
part records and inconsistent file identities. It does not inspect executable file
contents, prove that a claimed source or hash exists, resolve a dependency, inspect a
concrete mount, or establish a kernel check. Directory and dependency link entries of a
mounted view are checked by the later delivery admission. The package manifest includes
no run, publication status, owner, date or verdict.

The implementation uses the existing canonical JSON subset and checks exact input bytes
when decoding a canonical descriptor. Build metadata is bounded to 1 MiB, with at most
256 direct edges and 256 declared inputs. Option strings, nesting and entry counts are
bounded. A file may be at most 1 GiB and a package may list at most 500,000 files. The
initial in-memory path also bounds metadata conservatively before canonical encoding.
The large-package route needs a separate paged implementation and qualification. These
limits are not changes to the running service or evidence of capacity.

## Source tree identity

`qed.source-tree/v1` names the staged source mount used by `BuildInputs.source_tree_sha256`.
The root is an implicit directory of mode 0755. Every other directory, including an empty
one, has an explicit entry of that mode. Each regular file records its relative UTF-8 path,
normalized mode 0644 or 0755, byte length and SHA-256 of its exact bytes. Entries are sorted
by their path bytes and every parent is a listed directory. The portable path syntax rejects
empty and dot components, controls, backslashes and whiteout names. The source profile also
refuses `.git` and `.lake` components at any depth, paths over 4096 bytes, components over
255 bytes and paths deeper than 128 components. The staged source must omit Git and Lake
working metadata before it is mounted; the inventory never silently skips it.

The held verifier helper `source_inventory::capture_source_tree` reads every entry of a
frozen trusted-side source copy and enforces the normalized modes. It does not follow links
or accept hard-linked files or special files. Each file is read to its reserved byte length
and its path and descriptor identities are compared before and after reading. The shared
budget caps a tree at 65,536 entries, 64 MiB per file, 512 MiB of file bytes in all and
32 MiB of descriptor metadata. `verify_source_tree` compares a new measurement of the
entire frozen tree to the selected descriptor. Neither operation creates or modifies files.
The caller must stop all writers and keep that exact tree frozen for the build, using a
blocking task for capture. These helpers do not identify a repository, establish that a
commit names those bytes, or establish source entitlement.

The native two-module Base fixture at Git commit `9213b7890f0b4b2a7bc6d97dc2ebb54cc2ea743b`
contains a directory and four source files, with 256 file bytes. After staging that commit
without Git or Lake metadata, the separately computed descriptor digest is
`d7d2e0450e7672545dc38a40b586be6378b664b8b701f83beefa0d43f4e7709c`. The verifier test
uses the exact staged fixture and checks this identity. It establishes no verification or
redistribution right.

## Resolve an exact selected closure

`package::resolve_closure` is a held, pure graph planner for the resolved selection
part of ADR 0031. It is independent of the future authorized database lookup and never
searches by name, follows a branch, selects a latest result, fetches source or reads
artifacts. The caller supplies pinned direct edges, exact package manifests and the
qualified toolchain's complete module and part inventory. A trusted access and
admission adapter must establish, for each exact manifest and scoped build key,
current admission, complete measured import coverage and public redistribution rights
for all inputs and outputs. The `SelectedPackage` and `ToolchainSelection` inputs are
not deserializable request records. The resolver cannot establish eligibility itself.
Missing, unauthorized, revoked or wrong selected pins are unavailable; it does not
look in a different scope or fall back to another manifest of the same build key.

The initial planner accepts only public stored selections, including those separately
authorized for a private request. The plan retains the request scope. A private
request's association with those packages is not suitable for public publication.
Private stored packages and private delivery are unsupported. Every selected package
must have the exact requested toolchain manifest, platform, build profile and layout.
Its manifest digest and canonical build key are checked; the source tree and subdirectory
are bound by that key. This layer does not re-inspect source bytes. The conservative
initial profile accepts only `lean` dependency edges with empty options and no declared
external inputs. The later qualified adapter may support additional roles, options,
source types and declared inputs; do not infer compatibility from those fields alone.

The planner rejects missing exact transitive pins, unused selections, duplicate build or
package identities, multiple manifests for one selected build key, duplicate dependency
names, package/source identity conflicts, cycles, and overlapping module roots
including the toolchain and QED's synthetic replay root. For each module it compares every
selected external import part to the exact module record of a reachable pinned dependency
or the exact toolchain inventory, preserving import order in the immutable manifest. Local
part agreement and local acyclicity are checked by the manifest validator. A transitive
package is available to its dependent, never an unrelated sibling merely present in the
overall delivery. Plain and split-part descriptors are supported. Import modes are measured
opaque labels; checking a matching selected subset does not prove that it is the complete
view Lean or a checker reads. The trusted admission adapter still has to establish that
coverage and the `module.closure_sha256` graph digest under a qualified mode. The planner
neither invents that digest's schema nor turns a matching part into kernel evidence.

The closure planner preserves every ordered module import entry. Native Lean
4.33.1 ordinary and module-system fixture headers contain both runtime and
meta imports of Init. Repeated explicit imports also retain identical adjacent
entries. Each entry must match the exact selected module and part hashes.
Do not deduplicate by module name or mode. The measured import-view admission
still establishes the actual flags and complete part selection.

ADR 0031's graph limits apply: 256 distinct packages, longest path of 32 packages,
4,096 edges including the root edges, and 16 MiB of compact descriptor metadata.
The metadata bound counts the complete supplied package descriptors and toolchain part
inventory, conservatively including file listings, rather than only manifest digests.
It is checked before canonical JSON allocation. Large closures need a separately qualified
paged route. Fetch, active resolution time and build budgets belong to the later adapters.

The result `qed.package-closure-plan/v1` has canonical bytes and a digest. It retains exact
ordered root and per-package edges, pinned profile/toolchain/platform/layout and visibility,
toolchain roots and the supplied toolchain module inventory digest. Package entries are in
dependency-first order with ties by manifest SHA-256, independent of the order the caller
supplied selections. The inventory digest supplements the independently qualified full
toolchain manifest identity; it is not its replacement. No object is delivered, no
signature is issued and no verdict or public entry is written. The held plan is not yet
ADR 0031's final signed `qed.closure/v1` delivery record. Both future internal and external
paths must use the same authorized selection and plan rather than separate resolution rules.

## Lake transport identity

`qed.lake-transport/v1` is a separate held descriptor for stock Lake mapping and archive
bytes. It references an exact package version digest and the raw mapping's SHA-256 and
length. Each archive record binds the ordered mapping's input hash and Lake archive hash
to an independently measured archive SHA-256 and length. The 64-bit Lake hashes are cache
indexes, not module identities or cryptographic digests. The parser accepts the observed
`2026-03-17` mapping header and distinct input-to-`.ltar` pairs. Other facets and repeated
input or archive hashes are outside the first profile. No `.ltar` is a mounted package
file. This layer neither reads an archive nor establishes what went into it.

The initial parser bounds a mapping to 16 MiB, 65,536 rows and 128 bytes per row, and a
transport descriptor to 16 MiB with individual archive lengths at most 1 GiB. The test
fixtures contain the actual native 4.36.0 two-module and 187-module Batteries mappings.
A separate Batteries readback matched all 187 mapped archive SHA-256s to the per-module
archives. The extracted `.olean`, `.olean.private`, `.olean.server`, `.ir`, `.ir.sig`,
`.ilean` and `.c` files matched their respective build files byte for byte. Each of the
187 extracted build traces preserved `depHash` and `outputs`, but none matched the full
original trace bytes. The archive-to-module association, member identities, trace
semantics and checked import views remain separate capture gates. A valid mapping and
transport descriptor cannot authorize a read, prove a theorem or admit artifacts.

The held `qed_verify::lake_capture::capture` helper reads a frozen trusted-side producer
copy. The caller selects the canonical project and isolated cache roots, the exact raw
mapping file and the qualified list of the project's own modules. It compares every
mapped cache archive to its per-module producer archive using independent SHA-256 and
length measurements. Each mapping row matches exactly one module; duplicate or missing
matches fail. The helper measures the ordinary `.olean` or all five split module parts
and the `.ilean`, `.c` and original `.trace` bytes in separate lists. It does not extract
archives or establish that the producer files are their members. It checks file identities
before and after reading and does not follow symbolic links. Lake may share the producer
and cache archive inode. The caller freezes all writers and hardlink aliases across the
selected roots, or first copies the bytes into an independently owned private tree. A
per-file identity check alone is not a global freeze. The initial limits are 8192 modules,
16 MiB per map and archive, 64 MiB per other file, and 512 MiB across all reads.

On the native 4.36.0 Batteries fixture, this helper associated 187 mapped archives
(9,728,138 bytes) to the 187 producer modules and measured 144,540,176 bytes in all,
including both archive copies and the split parts and metadata. Three unoptimized macOS
unit-test runs took 4.3, 4.4 and 5.1 seconds. The two-module ordinary Base fixture also passed. These
were read-only local measurements with a placeholder package version digest; no record
was admitted or published. Integration must supply the exact immutable package digest,
freeze the producer copy, and run the synchronous helper off the asynchronous job loop.

## Next implementation gate

The next data adapter must use the same scoped build key and immutable manifest digest
on both the worker and external reads. Existing log and module blob methods do not
establish exact object version publication. The held [artifact allocation protocol](package-artifact-port.md)
selects an independently verified immutable version through a scope-bound Postgres
transaction. It avoids conditional writes at a shared digest key, which the current
provider does not support on versioned buckets. The real provider's exact-version,
permission, retention and restore semantics remain qualification gates. A verified byte
read is not a proof verdict.

The database migration and lookup should be additive. Record immutable package manifests,
scoped build keys, exact artifact versions and admission evidence separately. The
worker and web must use one shared authorized lookup, never a direct public lookup by
unentitled digest. Until that path is reviewed and qualified, the descriptors remain
unused by verification and listing.

## Strict source pins

`LakeSourcePins` accepts the observed 1.1.0, 1.2.0 and 1.3.0 lockfile formats
in the initial public pure-Lean Git profile. It preserves the raw SHA-256
and length, package metadata and ordered exact HTTPS Git commit pins,
including subdirectories and the inherited flag. The recorded author ref
is metadata. An unknown layout, unsupported source or config kind, missing
pin, repeated name, malformed file or exhausted limit is an error, never
an empty dependency list. The initial reader is bounded to 1 MiB and 256
pins.

A lockfile is a flattened assertion of one workspace's selection. Direct
pins do not establish the complete DAG or guarantee that the separately
fetched child packages match their own configuration. The isolated source
resolver must inspect and verify those facts before constructing
`BuildInputs`. This parser neither authorizes a repository fetch nor chooses
a package, checks code or establishes redistribution rights. The previous
legacy project mounting logic remains unchanged until this strict resolver
path is qualified.

## Stock Lake package override

`package::project_lake_overrides` is the held pure projection from the original strict
Git lock and the separately resolved `ClosurePlan` to a stock Lake `--packages` JSON
file. The caller provides the exact `PackageVersion` descriptors selected by that plan.
Every flattened lock pin must match one manifest's package name, canonical repository,
commit and subdirectory. The manifest digest and build key must be the exact plan's
selection, even when another build of the same inputs exists. The flattened inherited
flags must match the direct edges of the plan. Every edge, including a transitive one,
must name its selected package exactly; aliases, missing, repeated and extra selections
are refused. The projection uses the closure's metadata budget and does not resolve
or admit packages.

The override preserves the lock's package name, order, scope, inherited flags,
`fixedToolchain`, config and manifest names and standard Lake layout. Each Git source entry becomes a
path entry of the form `../dependencies/<manifest_sha256>`; the Git-specific fields
remain in the original lock.
The caller selects the path-entry format from the qualified Lake binary: 1.2 omits
`copy`, 1.3 sets `copy: false`. A newer source lock is refused by an older reader.
The deterministic JSON has no extra QED fields. The projection separately retains the
exact raw source-lock digest and length, closure-plan digest and generated JSON digest.
The original lock's bytes stay on the source mount and are never rewritten. Private
request associations remain scoped as in the underlying closure plan.

The native Lean 4.33.1 Base/Mid experiment with read-only dependency files failed when
its private Lake cache was empty: Lake tried to change permissions on the dependency's
files. With a private copy of the exact preseeded dependency cache and
`LAKE_RESTORE_ARTIFACTS=true`, it built only Mid, and the actual `Mid/Core.setup.json`
`importArts` entry named Base's read-only local `.olean`. The native Lean 4.36.0
Git-pinned Batteries client also built only the client theorem with the original
Git lock unchanged, the source checkout without `.git`, a stock `--packages` path
entry, private preseeded cache and restore enabled. Its actual setup `importArts`
entry named all five local read-only parts of `Batteries.Data.AssocList.Basic`.
These are native transport observations, not verified delivery or replay evidence.

The full-replay worker stages and independently checks the exact mounted package and cache
bytes. It uses a private writable cache, binds the qualified restore behavior, and retains the
measured import paths and hashes as readback evidence. The emitted paths are logical destinations, not authority to mount
or read them. A Lake cache hit or successful build alone cannot establish these checks.

## Pending library builds

A resolved scoped build key selects one durable library request. The
`registry_library_requests` ledger stores exact canonical `BuildInputs` bytes.
Postgres independently binds their SHA-256 to the key. The request adapter
validates the canonical encoding and compares the stored bytes before returning
an existing ID. Public and owner scopes are separate. The caller must resolve
and authorize the scope before calling the adapter.

Pending requests have no job ID. There are at most 256 pending requests across
scopes, with a unique bounded pending slot per request. At the limit an existing
exact request still returns its original ID. Selecting a free slot is
serialized in one database transaction. SQL constraints enforce the bound.
This limit is an initial policy for requests awaiting a scheduler, not a count
of running verifications or provisioned workers.

When the library scheduler is qualified it must insert one ordinary `library`
job into `jobs`, associate that ID and free the pending slot atomically. Jobs
remain the sole runnable queue. This cut does not create that job, claim leases,
assign capacity or authorize an artifact write. No existing worker or API calls
the adapter. The worker role may read and append pending records, but may not
attach a job, replace an input or delete a request. The site and signer have no
access to these records.

Before any library job is enqueued, the library scheduler must qualify its
capacity gate, lease fencing, durable step allocations, adoption and readback.
The existing claim path treats non-`verify` kinds as outside the verify budget;
its expired lease release and worker shutdown update every matching running
job, including future library jobs. The ordinary worker must exclude library
jobs from those operations and from its reaper once the dedicated library
scheduler owns them. The initial ledger changes none of that ordinary behavior.
## Project an ordinary measured import view

The v1 verifier projection `package_view::project_ordinary_module` consumes an
independently bound Lean 4.33.1 ordinary module observation. Its caller supplies
the source file SHA-256 from the frozen source tree, the authorized root binding,
the pinned toolchain manifest and exact module-part inventory, and the exact
selected dependency manifest. It accepts one local root, one toolchain root, and
at most one dependency root. It retains the unique-role profile. The separate dependent
`project_dependent_package_module` projection uses v2 normalized views. It fixes one distinct
root slot per selected immutable manifest in exact original lock order and supports at most
five flattened dependencies.

The record names the actual single selected target `.olean`, exact source digest,
and ordered direct import entries. The `lean4331-aN-eN-mN` mode encodes the
actual import-all, exported and meta booleans in that order, with `N` either
zero or one. Repeated imports remain distinct entries. Local and dependency
modules must have ordinary, unambiguous data views; the dependency parts and
ordered module-relative imports must agree with its exact manifest. The pinned
toolchain may load split parts with multiple candidate slots for one data object.
The record lists the complete measured loaded part group, not an inferred
unique data choice. Every observed toolchain part must match the pinned inventory.

The canonical `qed.ordinary-package-import-view/v1` measurement retains the
complete effective import graph, actual flags and candidates, part digests,
region metadata and finalized order. Ephemeral absolute paths are replaced by
ordered root slots named by local ownership, the toolchain, or the exact
package manifest SHA-256. The toolchain digest is also explicit. Search order
and every root slot remain part of the identity; adding an unused root can
change the digest. The module's closure SHA-256 names these exact canonical
bytes, which the caller must retain. This profile bounds measured regions to
512 MiB in total, with a 32 MiB per-part limit and 32 MiB normalized metadata
limit. It does not support split or ambiguous non-toolchain data views, actual
source entitlement, delivery admission, checking equivalence or proof coverage.

## Assemble the frozen ordinary package output

`lake_capture::measure` first measures the complete selected map, cache archives,
producer archives, module parts and associated Lake output files without a package
manifest digest. The previous `capture` entry point still makes that measurement
and binds transport to a supplied manifest identity. The new producer assembly
measures first and binds transport with the newly computed manifest digest.

`package_producer::StockHashPlan` prepares a separate offline read-only step with
code-owned `LakeFileHash.lean`, a sorted exact producer file list, pinned Lean
4.33.1 and only the selected toolchain's library on `LEAN_PATH`. It requires the
trusted executor's successful terminal readback and matches the report to the exact
measured files. It independently re-hashes the frozen files after the native step.
The helper computes `Lake.Hash.ofByteArray`, the operation used by stock Lake's
`computeBinFileHash`. A `.trace` hash names the original producer trace bytes. It
is not an archive member, the normalized restored trace, a Lake output index, or
an inferred `depHash`. The archive hash comes from the measured map association;
it is not substituted for a module part's file hash.

The assembler accepts the exact frozen pre-scaffold source tree, selected build
identity and independently bound ordinary module projections. Each projection
is opaque: the record and normalized view are derived and consumed together.
Callers can read either without replacing it. It requires all
captured modules to match one projection, its source `<module>.lean` SHA-256 and
its exact ordinary producer `.olean`. The normalized view bytes match the record's
closure digest, target, toolchain and selected dependency root. Source regular
files are listed with the separate source role and no inferred Lake hash. The
initial mounted file profile uses normalized mode 0644 and refuses executable
source files and other unsupported output paths. The source tree still names
all directories. The manifest lists producer `.olean`, `.ilean`, `.c` and `.trace`
identities; the last three are Lake transport/build metadata, not checked replay
parts. It includes no archives or generated `.hash` sidecars. The result retains
all normalized view records with a total 512 MiB metadata bound, the exact package
manifest, and the separately bound transport measurement.

Assembly requires immutable source during build and no producer writers throughout capture,
observations and native hashing. The trusted admission adapter checks mounted delivery, cache
restoration and archive member readback against these measurements, as well as source
entitlement and required check evidence. Assembly alone establishes no admission or verdict.
Dependent assembly lists only own-package artifacts and validates the normalized root roster
against the exact complete selected closure.

## Deliver immutable dependencies and seed a private Lake cache

`registry_delivery::stage` takes an independently selected exact package manifest,
source tree descriptor, Lake transport descriptor and original mapping bytes. A
trusted caller must establish entitlement, admission, the immutable toolchain
profile and the artifact source. All writers must be stopped; a failed stage
consumes the private run. The filesystem adapter accepts a separate frozen
directory of SHA-256-addressed byte objects. It refuses noncanonical paths,
symbolic and hard links, special files, changed metadata and length mismatches.
Every destination is new, without links, and its complete SHA-256 and length are
independently checked while copying. No archive is extracted at this stage.

The initial ordinary `registry-v1` profile reconstructs every original source
directory, including empty directories, at mode 0755 and matches every source
file to its exact manifest record at mode 0644. Each module has the exact
canonical source path and one `.olean` with the associated `.ilean`, `.c` and
original `.trace`; no other producer file is assigned. The dependency tree is
staged beneath `dependencies/<manifest SHA-256>`, without `.git`, Lake config,
setup reports, preexisting sidecars or mounted archives. The build executor
must mount this tree read-only, with a separate private writable cache.

The stock `.hash` files for `.olean`, `.ilean` and `.c` are their independently
measured Lake hashes, exactly sixteen lowercase ASCII hex bytes without a
newline. The original trace's separately measured byte hash is never used
as a build input hash. Instead, the bounded, exact original trace is parsed:
schema 2025-09-10, `synthetic=false`, ordinary output roster, and a unique
`depHash` in the exact measured mapping. Its output cache names must equal the
independently measured file hashes and extensions. For each such module the
stager generates the stock schema 2026-02-25 output record with `service=null`.
The private cache contains new verified byte copies of each named artifact and
each exact transport archive. The same 64-bit cache name may be shared only
when the entire SHA-256 and length agree. No old mapping output is carried over.
The run is bounded to 256 packages, 8192 modules, 131072 entries including
generated directories, 2 GiB of copies and generated bytes, 16 MiB of retained
delivery path metadata, 64 MiB per ordinary file, 4 MiB per original trace and
16 MiB per archive.

These are delivery identities, not archive membership, proof coverage or
permission to omit checks. An independently verified transport archive still
needs an actual bounded membership and restoration qualification. The worker
must supply the exact authorized selections from its resolved closure, enforce
the read-only mount readback and check the actual import view. No production
job, registry entry or verdict uses this held adapter yet.

The opt-in `native_package_producer` test runs stock Lean 4.33.1 under native
macOS sandbox-exec with network denied and writes allowed only to the command's
writable and scratch roots. It builds a two-module Base, measures all producer
files and actual map, runs the pinned native Lake hash step, binds both observer
reports against the independently captured full toolchain manifest and assembles
the exact package descriptor. It transfers only manifest and transport objects
into a separate digest-addressed fixture directory. The new adapter derives the
immutable Base tree and private cache; the actual stock Lake path override from
`RegistryBuildPlan` builds Mid. The test checks the effective Base path in
Mid's actual setup report, absence of a Base rebuild, the new mapping row, and
unchanged staged dependency, frozen object store and private seed file identities.
Two native runs measured Base at 0.969–2.974 s and Mid at 0.346–0.476 s
(Lake compiled only Mid.Core). The final run derived the private seed in 7 ms.
The Base package contained two modules, thirteen manifest
files and two mapping rows; the derived cache contained ten seed files.
It uses explicit fixture provenance and does not establish production sandbox or
admission. Run with `QED_TEST_LEAN_4331` set to the exact toolchain root,
`QED_TEST_TOOLCHAIN_MANIFEST` to its separately captured canonical manifest,
and `QED_TEST_VIEW_REPORT` to the separately built pinned observer executable:

```sh
cargo test -p qed-verify --test native_package_producer -- --ignored --nocapture
```

## Compare ordinary package module views to the full-fresh view

`import_coverage::check_package_ordinary_coverage` compares independently bound
ordinary module and full-fresh reports from the same pinned observer. The first
profile permits only the toolchain and one local package root, with the fresh
report's separate synthetic replay root. The target is itself measured in the
full-fresh graph and must have the same ordinary `.olean` identity, declarations
and ordered direct import entries. Each imported module is compared to the
corresponding full-fresh row by role, exact part identities, measured flags and
ordered declarations. The relative order of matched rows and root search order
must agree. The full ordered toolchain roster must be equal. Unused local rows
are permitted; the caller compares every package target independently. A changed
roster or unsupported profile must use ordinary verification without package
admission.

The initial comparison supports both pinned observer profiles. Lean4Lean's
standalone finalizer does not report IR/server selection; the comparison does
not infer such selection from loaded bytes. This is evidence about the measured
views, not a checker result or authority to omit a replay. Later admission binds
actual checker exits, tools, full-fresh root, module targets and checked scope.

The native qualification generated `QedRoot` with pinned `QedModcheck` over
`Base.Core` and `Base.Unused`, observed independently with both pinned readers,
and bound the actual files before comparing `Base.Core`. Each full-fresh report
contained 634 modules; the standalone report contained 631 imported modules and
3,156 measured loaded parts including the target. Both comparisons passed. The
opt-in `package_ordinary_coverage_native_base` test accepts the absolute fixture
directory through `QED_PACKAGE_ORDINARY_COVERAGE_SAMPLE` with the four reports
`lean-fresh.json`, `lean-module.json`, `lean4lean-fresh.json` and
`lean4lean-module.json`. The fixture's original measured roots must remain
available. It does not test production sandbox admission or checker outcomes.

## Durable public package admission and exact delivery index

Migration 0406 adds an append-only public package index. A scoped build key can
name several immutable package manifests, and each manifest can name several
exact Lake transport descriptors. Neither is a preferred or latest pointer.
Admission is unique for an exact signed verification. It records the run,
attestation, log entry, selected signed head and trusted key identity, coverage
record and reviewed source policy. No row edits a verification or verdict.

The trusted coordinator passes `PublicProjectLogEvidence` from the exact signed
public project reader, the candidate's canonical manifest, source tree,
toolchain and build profile, raw map and its exact transport descriptor, the
coverage bytes, and every normalized module view. `PublicSourceEntitlement`
binds the canonical repository, commit, subdirectory and exact source-tree hash
to an explicit reviewed redistribution decision. The first permitted SPDX
identifiers are MIT, Apache-2.0, BSD-2-Clause and BSD-3-Clause. A licence string
or repository URL does not establish rights. The independently reviewed policy
and review evidence must exist in the coordinator's trusted store. The adapter
uses the configured current policy semantics digest and exact reviewed source
evidence digest allowlist. An older policy cannot authorize delivery under
different semantics. Adding an unrelated reviewed source does not remove prior
permission. Removing a review digest refuses subsequent delivery.

The leaf admission profile is dependency-free ordinary Lean 4.33.1. It
requires the exact successful counted `build:registry-project` step and the
successful noncounting `capture:registry-package` step of the same sealed
passing project run. An ordinary fallback build cannot authorize admission.
The source lock, build and closure identities, canonical descriptor digests,
coverage report's preceding step hashes, checked export identity, both observer
steps and their complete module/fresh view roster, and synthetic root bytes are
bound. The source tree's regular file listing must exactly match the manifest.
The required transport check is a separate offline stock leantar Job. It reads
the exact retained archive files and a code-owned input map on read-only mounts.
Each archive restores into its own fresh output directory with the exact Lake
input hash. The trusted verifier measures the complete returned file and directory
roster, length and SHA-256 of each restored OLean, ILean and C file. These must
match the independently measured producer files, including the OLean already
checked by the counted fresh kernels. The reconstructed trace is intentionally
different from the original producer trace because Lake removes its diagnostics
and reinjects the input hash. Its schema, exact input hash and every referenced
Lake output identity must match. The sealed coverage v2 report embeds the exact
archive readback records; admission revalidates them and the measured terminal
Job/Pod evidence of both counted kernels, five advisory export readers, the
build, module check, exporter, two observers and stock hash/readback steps.

Every delivery/evidence object, including the descriptor bytes, normalized module
views, raw observation files, synthetic root, coverage bytes, exact map and all
archives, must have an existing public immutable artifact selection with its
exact SHA-256 and length in the configured storage namespace. Composite foreign
keys enforce those identities. Late logical links cannot be inserted into a
sealed manifest, transport or coverage index. A failed admission leaves no
partial logical index.

Both insertion and reads check the current public verification, candidate,
build, project and finished run intersection; private batch associations are
excluded. Exact signed entry/head coordinates remain part of the admission.
`PublicPackageIndex` resolves only a selected build key, package/transport
manifest identity or exact logical object within those identities. An archive
lookup must name both Lake map hashes and the exact package and transport
SHA-256 values. Evidence lookups also name the exact verification and attestation.
The returned allocation version is internal; it is not an arbitrary storage
path or a delivery URL. The actual allocated-artifact reader must still verify
the exact version's bytes. The web and log signer roles have no raw access to
these tables. There is no route, pending-capture promotion or worker selection
in this migration. Admission before a signed head is unavailable.


## Pending package capture before a signed head

Migration 0407 retains one immutable capture for the exact public verification,
sealed passing attestation, log entry and reviewed source decision. It uses the
same descriptor and coverage validation as the signed admission path, except
that a signed head need not exist yet. Every descriptor and evidence file has an
exact public immutable artifact selection in the configured store. Objects and
header commit together; the object roster is sealed once the header exists.
PostgreSQL stores identities and references, not the artifact bytes.

The trusted coordinator can enumerate a bounded batch of candidates covered by
an available log head. A covering-head observation is not a signature check.
An exact pending fetch classifies the current state and gives internal allocation
versions only for candidates ready for the signed check. The coordinator must
read and verify those bytes, obtain the exact independently verified signed
public project evidence, and call the separate public admission transaction.
Pending records cannot authorize any public delivery. The public index accepts
only a signed admission. Successful admission is derived from that immutable
index rather than a pending-record update. The pending fetch distinguishes a
missing covering head from a head beyond the supported proof bound, revoked
source policy, changed store, ineligible current run or conflicting admission.

## Exact source and stock Lake lookup

Migration 0409 indexes the canonical repository and subdirectory, full Git
commit and exact toolchain manifest digest. The digest includes the toolchain
platform. `PublicPackageIndex::discover_source` returns up to 64 current signed
admission records in deterministic manifest, transport and verification order.
It reports truncation and ambiguity. Even two independent admissions of the
same output remain separate records. There is no preferred result or latest
pointer. The current reviewed source policy and configured store constrain the
lookup. It does not fetch a repository or expose pending captures.

`find_archive` takes both the exact package manifest and exact transport digest
and a stock Lake archive hash. The unique transport-local mapping supplies the
input hash, then the exact artifact lookup rechecks admission and policy. The
internal allocation version is not a download URL. Its bytes still require the
independent SHA-256 and length check. There is no global 64-bit lookup.

## Public delivery read boundary

Migration 0410 retains the current independently reviewed source policy,
configured immutable store and trusted log key in one worker-reconciled row.
An absent or disabled row permits no public delivery. The web process must
also supply its own matching configured policy, review digests, store and log
key. The two policies are intersected for each lookup. Adding a reviewed source
preserves the existing rules; removing its digest refuses further delivery.

The web role cannot read the artifact ledger, pending captures, admissions or
raw logical links, and cannot write the current policy. It can call only fixed
read-only public selectors, which enforce current signed public eligibility and
the exact requested logical artifact. The log signer has no access to these
selectors. The selectors are confined to the migration schema and public scope.
The authorized worker reconciles this policy from the current trusted deployment
configuration. Coordinate policy changes through that reconciler; do not run
conflicting policy configurations concurrently. A disabled configuration must
reconcile to a disabled row. The independent web pins remain necessary during
an update. The internal selected allocation version still needs exact-byte
verification before it is sent to a client.

## Public read surface

The web service uses the public reader role to discover exact signed admissions and resolve
logical objects. Configure the same `QED_REGISTRY_STORE_SHA256`,
`QED_REGISTRY_PUBLIC_SOURCES` and `QED_REGISTRY_LOG_KEY_HEX` as the authoritative worker.
The worker reconciles the current source policy into the database; every public lookup requires
both the worker's current policy and the web process's pins. With no configured pins, the
package delivery service is disabled.

Set `QED_ARTIFACTS_BUCKET`, `QED_ARTIFACTS_ENDPOINT` (HTTPS) and
`QED_ARTIFACTS_REGION` to the selected store namespace, without a prefix. The web reader
requires a separate explicitly supplied credential in `QED_REGISTRY_READ_ACCESS_KEY_ID` and
`QED_REGISTRY_READ_SECRET_ACCESS_KEY` (optional `QED_REGISTRY_READ_SESSION_TOKEN`). Its
provider policy allows exact-version reads only under the public `allocations/` namespace.
There is no implicit worker credential fallback. Qualify the concrete credential and provider
policy before enabling delivery.

The REST and MCP contracts are in [api.md](api.md) and [mcp.md](mcp.md). Every object read
selects an exact immutable provider version, verifies the whole bounded object and checks current
policy and selection a second time before returning bytes. These checks also apply to a cache hit
or a wait for the same exact version. Each web process holds at most eight simultaneous package
responses of at most 16 MiB each. A cacheable read and any wait share a 30-second deadline.
Checked immutable package-name and revision metadata are cached, with a 256-entry bound. Verified
public bytes have a separate 8 MiB and 128-entry resident cache, with a 1 MiB per-object limit and
60-second expiry from insertion. This cache keys the exact scope, store, generation, version,
SHA-256 and length. It rechecks the digest and length on each hit and grants no authorization.
Public responses remain `no-store`. Withdraw the current QED entitlement to stop delivery; a
storage ACL change alone does not revoke bytes already checked and retained in memory. See
[operations.md](operations.md#public-package-byte-reads) for bounds and metrics. Stock Lake uses
the package name as scope and the exact manifest and transport endpoint prefixes.

## Full-replay worker consumer

The worker selects every exact Git pin in the root's flattened Lake lock. Each pin
requires exactly one currently deliverable, independently signed public admission
for the repository, commit, subdirectory and selected toolchain. The package name,
build profile and manifest digest must also match. The consumer has no latest-version
selector. After staging it repeats the exact public discovery and eligibility checks for
every selected admission.

The root's direct edges come from non-inherited pins. Inherited pins must be reachable
through the exact dependency edges of those selected manifests. The closure planner
validates the graph, the selected builds, and the imported module identities. The
stock Lake override projection checks the original lock against the entire selection.
A passing dependent package is eligible for separately measured v3 capture with at most five
flattened pins and 16 own modules. Both pinned observers must agree on the complete fresh
replay, including unused dependency modules, and match every own standalone view in strict
relative import order. A different order or unsupported shape keeps the ordinary verdict but
withholds package admission. Own artifacts alone enter its manifest and transport. The capture
binds the exact original lock, closure and override identities, ordered per-child signed
admission coordinates, own and full replay rosters, and immutable root slots. It independently
checks each selected child, including its original committed flattened roster. A child head
must precede the parent's log entry. Pending capture retains this lineage across signature wait
and restart. Migration 0414 and the read selectors recheck the entire flattened roster under
both the active policy and the calling reader's independent pins. Withdrawing any selected
child refuses descendant delivery. See [dependent capture evidence](research/registry-dependent-capture.md).

This profile limits each run to eight selected packages, 2,048 logical payload objects
and 256 MiB of payload bytes. Each package is further limited to 1,024 objects and 128 MiB.
Repeated digests count separately toward the budget. The worker checks the remaining
budget before downloading payload objects. Descriptors and individual payload reads
retain their existing provider read limit of 16 MiB. Network resolution and the final
admission recheck share a 120-second cutoff. Only one package and one object are fetched
at a time per run. The stager separately bounds the expanded run tree and checks every
copied object's SHA-256 and byte length. Local filesystem staging is fully awaited; the
cutoff cannot cancel an operating system I/O call. A late result cannot select the registry
build.

Every selected dependency library is mounted read-only and participates in the ordinary
module checks, export, axiom analysis and all configured kernel replays. The build step
records every selection in `registry_dependencies`, in original lock order. Each entry names the complete original Git pin, build key, manifest, transport, verification,
attestation, exact log entry, signed head and signing key.
The older `registry_dependency` field retains its exact six coordinates (manifest, transport,
verification, attestation, signed head sequence and digest) when exactly one package was selected.
It is null otherwise. It does not replace the complete typed lineage. Resolution, staging or optional build failure takes
the untouched original checkout through ordinary dependency fetch and verification.
A failed counting check after a successful registry build still decides the run.

The native transport experiment in `scripts/bench/lake-registry-multi` also checks stock
Lake with Client -> Mid -> Base and an additional direct Alt dependency. All three local
rounds loaded exactly the three used archives and rebuilt only Client; all nine restored
compiled parts matched their producer bytes. This is transport-only evidence, not a QED
signed multi-package admission.

Exact source discovery supports a build-profile SHA-256 filter. The worker supplies its qualified
profile; external REST and MCP clients can supply the same digest. The filter applies before the
result bound, and every returned admission names its profile. An older verified build under a
different image therefore cannot make a current exact profile lookup ambiguous. Two admissions
for the same requested profile remain ambiguous. No profile compatibility or preference is inferred.

The additive source-profile index keeps the exact branch indexed even with a generic prepared
plan. The local PostgreSQL 18 experiment `scripts/bench/registry-profile-lookup.sql` puts 100,000
synthetic profiles under one source commit. A naive optional-profile predicate removed 99,999
rows and touched 103,099 local buffers; the split exact branch used five index buffers, with
no other profile scanned (2,169.5 ms versus 0.438 ms on that run). This deliberately concentrated
fixture tests source filtering only, not the complete production admission join or HTTP latency.
