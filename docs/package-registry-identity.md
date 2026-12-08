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
