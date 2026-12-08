# Held package artifact port

This is the second held domain cut for the package registry in proposed ADR 0030.
It adds a provider contract and an immutable record contract. It supplies no real provider,
database adapter, build, API endpoint or admission path.

A final artifact identity includes the visibility scope, SHA-256 and byte length. Its
physical key is content-addressed within that scope. Public and owner-scoped paths are
distinct; equal private content in two scopes does not select one shared storage object.
A staging key also names a non-nil writer generation. Every object reference binds the
configured provider namespace identity and exact version ID. Receiving an ETag, an
unversioned key or a digest string is not enough. Authorization remains outside these
types, and private publication and delivery remain held.

The protocol is explicit:

- Begin staging with a conditional create and a checked input stream. Retain the exact
  response receipt. Independently verify the staged version's identity, length and hash
  before using it as publication input.
- Read that exact staged version again before the conditional final create. Retain the
  exact successful final creation receipt before any record operation. Independently read
  and verify the final version. Append its immutable record conditionally. A conflicting
  record must be the same scope, key, store identity and exact version.
- On a final create conflict, use only the already authorized exact record in that scope.
  Independently read and verify its recorded version. A missing record is a pending
  conflict. Do not consult a mutable latest object or infer authority from an occupied key.
- An interrupted verification or record operation may be retried with its exact trusted
  creation receipt. A lost or ambiguous creation reply without a receipt remains
  unresolved. Staging may use a new fenced generation. A known final receipt may resume
  verification and append. There is no one-shot production helper that drops the receipt
  after an error. Durable receipts and generation fencing are later implementation gates.

The coordinator bounds each external operation to a finite timeout. It hashes and counts
bytes in chunks of at most one MiB, with a finite chunk count and an artifact limit of one
GiB. The input stream must reach verified EOF. The adapter must not treat a failed or
partial write as successful. No whole-artifact buffering is needed in the coordinator.
The fake provider exercises these contracts, not provider runtime behavior.

The shared lookup returns a checked exact version reference. It returns no byte stream to
a published page or verifier. A later delivery adapter must use the same authorized exact
record and check bytes during restore, keeping temporary content inaccessible to a build
until all verification and admission checks pass. A byte check is evidence of content,
not of a successful mathematical check.

## Provider qualification

The abstract conditional-create protocol is not a claim of compatibility with the existing
Hetzner object store. Hetzner's [supported actions](https://docs.hetzner.com/storage/object-storage/supported-actions/)
state that conditional PUT and DELETE on versioned buckets are unsupported. Its
[object versioning guide](https://docs.hetzner.com/storage/object-storage/howto-protect-objects/protect-versioning/)
describes reads by explicit version ID. These are distinct capabilities. A versioned
conditional-create adapter cannot be enabled unless the actual configured provider,
versioning, retention, identity and permission semantics are qualified. An unsupported
operation is a hold, never a mutable read or ordinary overwrite fallback.

The existing Cloud infrastructure declares object locking for the artifact bucket.
This declaration alone does not establish the live configuration, exact-version access,
retention of referenced versions, or an immutable write contract. No production object
operation or configuration change is part of this cut.

A separate proposed design for the current provider would replace conditional publication
at a shared physical key with never-reused allocation keys and immutable version references.
Reserve each allocation under a fenced writer generation in Postgres. Use the allocation
key once, record the provider's exact immutable write version, and read that version back
to verify the bounded length and SHA-256. A trusted receipt with unknown outcome must not
be reconstructed from a mutable current object. Retry with a new fenced allocation.
Only after exact version verification, atomically append the scope/digest/length selection
in Postgres. An existing selection remains immutable and can be returned only after an
authorized exact-version read verifies it. Losing allocations are unreferenced; retention,
cleanup of abandoned allocations, and the protection of every referenced version require
tested policy. The selection must not rely on successful overwrites or conditional PUT
on versioned keys. Public and private scopes remain separate. A provider adapter must
establish exact version access and prevent stale workers from reusing an allocated key.

[Proposed ADR 0042](decisions/0042-select-immutable-artifact-allocations.md) and the held
allocation coordinator specify this separate model. The actual database allocation and
selection transactions, configured provider version IDs, write-once allocation fencing,
exact reads, permissions and retention remain qualification gates. It does not authorize
additional paid infrastructure. Neither alternative is activated here.

The held Postgres adapter in `qed_core::db::package_artifacts` now supplies the allocation,
receipt and selection transactions in migration 0404. It binds each instance to one
trusted resolved scope and store. Its dedicated writer leases are independent of current
verification jobs. The future library-run coordinator must establish the authority to acquire
them, and the future provider adapter must qualify exact-version writes and reads. No
web role can read these ledger tables. No current verifier, package API or provider uses
the adapter.

The held S3 adapter in `qed_core::package::artifacts::allocated::s3` uses a
dedicated, explicitly configured client and an exact-version request protocol.
Its initial 16 MiB single-PUT limit deliberately excludes larger artifacts.
The local signed HTTP fixtures establish the client behavior, including no
retry or redirect after an uncertain write and no current-key access. They do
not establish the versioning, retention, credential or permission behavior of
a real provider. See ADR 0042's held transport section before considering
activation.
