# Immutable artifact allocation protocol

This is the held storage layer for the package registry in proposed ADR 0042. It
supplies an allocation coordinator, a Postgres record adapter and an exact-version
S3 transport. There is no active provider construction, package build, API or
admission route. A byte check is evidence of content, not a proof verdict.

A logical artifact identity includes the visibility scope, SHA-256 and byte
length. The physical key names a globally unique, never-reused allocation
generation within that scope. Every object reference binds the configured store
identity and exact provider-issued version. An ETag, unversioned key or mutable
current object is insufficient. Equal private bytes in two scopes do not select
one shared storage object. Entitlement remains outside this layer; the first
proposed live route is public only.

## Publication and readback

1. A trusted, scope-bound writer holds a current lease fence. Allocate and commit
   a new immutable physical key in Postgres before any write is dispatched. Never
   reissue a generation, including after an ambiguous or failed operation.
2. Send checked input to that key once. The stream must reach EOF with the exact
   length and SHA-256. Accept only the actual immutable version from the provider's
   response. A lost or ambiguous write response burns the generation; it cannot be
   recovered by reading the current key. A subsequent upload uses a new allocation.
3. Retain the exact receipt under the writer fence. Independently read its exact
   version and verify all bytes. In one transaction require the current fence,
   retained receipt and successful readback, then append the scope/digest selection.
   The row binds the length, store and version. No existing selection is replaced.
4. If a competing allocation won first, independently verify that authorized
   selected exact version. A missing or corrupt selected version faults and does
   not select the losing object. Resume an interrupted read or record operation
   only with the known original receipt.

The coordinator bounds each external operation by a finite timeout. It hashes and
counts bytes with chunks of at most one MiB, a finite chunk count and an artifact
limit of one GiB. It does not need whole-artifact buffering. A later restore adapter
must read the same authorized exact version and check bytes before dispatch. The
lookup returns a verified reference, not a byte stream to a public route or proof
process.

## Held adapters and production gates

The Postgres adapter in `qed_core::db::package_artifacts` supplies allocation,
receipt and selection transactions in migration 0404. Each adapter instance is
bound to one trusted scope and store. The dedicated writer leases do not yet
establish the authority of a library run. No web role can read the ledger tables;
the worker cannot alter or delete allocation evidence or replace a selection.

The S3 adapter in `qed_core::package::artifacts::allocated::s3` uses a dedicated,
explicitly configured client and an exact-version request protocol. Its initial
16 MiB single-PUT limit excludes larger artifacts. Local signed HTTP fixtures
check the transport behavior, including no retry or redirect after an uncertain
write and no current-key access. The coordinator and isolated database tests
check immutable identities, byte/EOF bounds, fences, competing allocation
selection, exact receipt recovery and authorization-scope separation.

The earlier conditional-create proposal at a shared physical digest key is
superseded. Hetzner's [supported actions](https://docs.hetzner.com/storage/object-storage/supported-actions/)
state that conditional PUT and DELETE on versioned buckets are unsupported. Its
[object versioning guide](https://docs.hetzner.com/storage/object-storage/howto-protect-objects/protect-versioning/)
describes explicit version-ID reads. Those capabilities must not be conflated.
The allocation protocol avoids relying on a conditional versioned PUT, and is the
only publication model implemented here.

The Cloud declaration of object locking does not establish the actual configured
provider's version receipts, exact-version access, permissions or retention.
Before activation, qualify those properties and bounded cleanup of abandoned
allocations, restore, and the finite resource and credential scope of the trusted
writer. The future library-run coordinator must establish writer authority and
adoption. Admission must independently bind eligible package manifests and checks
to exact selected artifacts, not infer eligibility from a storage receipt. See
[ADR 0042](decisions/0042-select-immutable-artifact-allocations.md) for the gates.
Neither this code nor the migration authorizes additional infrastructure or provider
operations.
