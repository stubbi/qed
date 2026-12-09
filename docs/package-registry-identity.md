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

## Next implementation gate

The next data adapter must use the same scoped build key and immutable manifest digest
on both the worker and external reads. Existing log and module blob methods do not
establish exact object version publication. Introduce a held artifact port with exact
staged and final object versions, checked length and SHA-256, conditional create without
overwrite, exact-version read, and refusal of a missing or different version. Test
ordinary publication, repeat, interruption, competing writes and reconciliation before
qualifying the production provider. A verified byte read is not a proof verdict.

The database migration and lookup should be additive. Record immutable package manifests,
scoped build keys, exact artifact versions and admission evidence separately. The
worker and web must use one shared authorized lookup, never a direct public lookup by
unentitled digest. Until that path is reviewed and qualified, the descriptors remain
unused by verification and listing.
