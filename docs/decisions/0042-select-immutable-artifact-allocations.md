# 0042: Select immutable artifact allocations in Postgres

Status: proposed, 8 Dec 2026.

Amends the shared physical key publication proposal in ADR 0028 and ADR 0030 for
providers that support immutable object versions but not conditional creation of
a versioned key. It changes neither the current verifier nor its existing blobs.

## Context

The package registry needs exact bytes, immutable publication and the same
artifact identity on the worker and external interfaces. An earlier conditional
publication proposal required conditional writes without overwrite and reads by
exact provider version. That unused alternative is superseded by this decision.

Hetzner's [supported actions](https://docs.hetzner.com/storage/object-storage/supported-actions/)
state that conditional PUT and DELETE operations on versioned buckets are
unsupported. Its [object versioning guide](https://docs.hetzner.com/storage/object-storage/howto-protect-objects/protect-versioning/)
describes reads of a specified version ID. A versioned conditional-write port
cannot assume both features are available from that provider. Cloud's declared
object-locking setting is not proof of the actual bucket configuration,
version receipts, permissions or retention.

## Decision

Use the versioned allocation model as the only implemented storage protocol.
A conditional-create protocol for a different provider would need a new reviewed
decision and qualification. The allocation model has two identities:

- A logical artifact is the exact visibility scope, SHA-256 and byte length.
  Scope is resolved and authorized by the trusted side. A private digest confers
  no access and public entitlement is established separately.
- A physical allocation is a globally unique generation UUID, scope, expected
  digest and byte length, configured store identity, and one actual immutable
  provider version ID. The store identity binds the concrete bucket, provider
  and versioning policy. The generation is separate from the library run's
  writer fence. It is never reassigned or reused across attempts or scopes.

The initial route stays public only. Private records have disjoint keys and
selection scope in the model and need their own qualified entitlement and
retention policy before activation.

A worker with a current fenced library run first checks its authorized selected
record. On a miss it prepares a new allocation request. In one trusted database
transaction, verify the lease, fence and scope and insert a globally unique
allocation marked dispatched. That is the only write grant for that allocation.
It is committed before the provider receives the request. A returned dispatch
must match the issued store, key, generation, scope, expected bytes and writer.
If the transaction fails or its outcome is uncertain, do not write. Retry only
with a new allocation generation.

Write to the allocated key once. No conditional PUT at a shared digest key is
required. The provider receives the one-use dispatch and a checked input stream.
The input must reach EOF with the expected length and SHA-256 before the write
can yield an acceptable receipt. A successful write response must contain the
actual non-null immutable version ID. An ETag, current key, listed version or
inferred response is insufficient. Do not retry that allocation key, including
automatic retries after ambiguous transport failure. A failed or missing response
burns that generation; a subsequent request uses a new allocation.

Retain the exact returned receipt before selection under the writer fence.
Reconciliation can use only that receipt and the exact response identity. Read
its exact version independently, checking the response version, length, SHA-256
and EOF, with finite timeouts and bounded chunks. Failed readback does not lead to
a selection. A known receipt can resume verification without rewriting its object.

After the exact read succeeds, append its checked receipt and atomically insert
the logical selection in Postgres. A unique key on scope and SHA-256 chooses one
verified immutable allocation. The row binds its exact length and provider
version. A conflicting row is not a second selection; require identical scope,
digest and byte length, verify the authorized selected exact version's bytes,
and return that version. No existing selection is updated. A missing or corrupt
selected version faults; an unchecked alternative is not silently substituted.
Provider migration requires a separately reviewed record and policy.

A subsequent read obtains the same scoped database selection and reads the exact
version. Neither a miss nor a hit consults the provider's mutable current object.
The losing allocations remain unreferenced by selection. Scope lookup alone
does not authorize package delivery, admission or a verdict.

## Durable records and transactions

Use additive migrations. Migration 0404 introduces the ledger below and dedicated
artifact writer leases while the planned library-run coordinator remains held.

| Table | Immutable identity and constraints |
| --- | --- |
| `registry_artifact_scopes` | `id` primary key; public singleton or owner identity; unique visibility and owner scope. Public has no owner, private has a non-null authorized owner. |
| `registry_artifact_allocations` | `generation` UUID primary key globally, never deleted or reassigned; scope FK, store identity digest, expected SHA-256 and length, canonical allocated object key, library run FK and positive writer fence, dispatch timestamp. Unique store and physical key. |
| `registry_artifact_receipts` | `generation` primary key/FK, exact non-null immutable provider version, receipt time and recorded writer fence; append once, with a unique generation/version pair. |
| `registry_artifact_byte_checks` | generation and exact version FK, independently measured SHA-256 and length, trusted check time, applicable writer fence; immutable successful byte-check evidence. |
| `registry_artifact_selections` | primary key scope and SHA-256; fixed length, generation, store and exact version; FK binds the exact matching retained receipt and byte check, selected time. No update or replacement. |

Use composite foreign keys or equivalent constraints to bind scope, digest,
length, store, generation and version throughout the selection. A second
descriptor with the same digest and a different length is refused, not placed
in a separate content address. A generation's dispatch and receipt identities
remain immutable; lifecycle events and adoption are append-only records. Retain
the generation identity even after an unreferenced object is reclaimed.

Transactions lock the current library lease row and require its unexpired
fencing value for dispatch, receipt retention and selection. Dispatch inserts a
new allocation rather than updating a previous one. Receipt retention inserts
the one returned version or confirms the exact same existing row. The selection
transaction checks the retained receipt and trusted verified bytes, then inserts
the scoped selection with a unique constraint. On conflict return the already
selected exact row only after authorization and identity checks. Revoke update
and delete for immutable records from ordinary worker access. No process can
set a verification verdict through these tables.

If a lease is superseded, its worker cannot retain a receipt or select an
allocation. A later worker can adopt an already recorded exact receipt only
through a separate fenced adoption transaction after the earlier writer is
fenced. It does not rewrite the object or change its returned version. A
receipt absent after an ambiguous write is never inferred during adoption.
Unknown write outcomes remain unselected allocated keys.

A dispatch is a trusted protocol guarantee, not a provider-enforced one-use
PUT. The concrete adapter must establish that no authorized code path reissues
a write grant or retries a dispatched key; disable implicit transport write
retries. Constrain writer credentials to their allocated keys and finite
lifetime, keep them outside submitted code, and qualify cancellation and stale
writer handling. A write already in flight when a lease changes may leave an
unselected object but may not publish a record. If a provider unexpectedly
contains additional versions of a key, an exact selected version cannot be
replaced by them. Treat duplicate writes as a policy failure; no code may
select a newer version from the key. Hold activation if these controls or exact
version retention cannot be established.

## Qualification

The held core implements this coordinator and its record and versioned
provider ports. Tests cover competing allocations for the same
content, private scope isolation, incomplete and ambiguous responses,
interrupted readback and selection, fencing, immutable record conflicts and
lookup of an exact selected version. A fake port does not establish real
provider or database behavior.

Before enabling a production route:

1. Implement and review the additive durable schema and allocation transactions.
   Test concurrent writers, unique generations across all scopes, same-digest
   length conflict, stale writers, lease adoption, ambiguous commits, retry and
   restart. A losing allocation must not overwrite the winning selection.
2. Qualify the configured provider using disposable authorized fixtures: actual
   versioned PUT responses, non-null immutable version IDs, exact version GET
   and response identity, retention and permissions. Check writer scope and
   transport retries. Unknown, unsupported or unversioned behavior holds the
   route. No fallback to mutable latest, conditional versioned PUT or overwrite.
3. Measure bounded chunks, timeouts, request and storage overhead, failed write
   and readback behavior, and cleanup of unreferenced allocations. Bound pending
   allocation count and bytes per writer and scope. Backpressure precedes new
   paid storage. Retain every referenced version and prove restore. Reclaim only
   exact unreferenced versions after closed writers, no references and applicable
   retention are checked; an unknown write stays unselected. Do not reclaim the
   generation identity. If retention prevents bounded safe cleanup, leave held.
4. Bind immutable package manifests and artifact selections into the common
   authorized worker, API and Lake lookup, with checks and delivery admission as
   separate evidence. Test the non-Mathlib dependency milestone. No artifact
   digest, checked byte or selection establishes a proof verdict.

The existing approved infrastructure and budget remain unchanged. The additive
migration is held in source. Nothing in this change applies it to the live database,
activates a provider, API route, verification job or delivery mount, or authorizes
additional spend.

## Held Postgres implementation

Migration 0404 and `qed_core::db::package_artifacts::PgAllocationRecords` implement the
six-table ledger, including a dedicated writer lease until the library-run coordinator
exists. The trusted caller supplies the already authorized scope, configured store
and its library run ID. The database issues fence 1, then increments by one only
after the prior lease expires. Scope and store cannot change across fences. The
adapter locks the writer row, checks the database clock after acquiring the lock
and rechecks expiry before committing each dispatch, receipt and selection. A
lost acquisition response leaves the lease to expire. Lease renewal and adoption
of retained receipts across fences remain held.

The worker appends immutable allocation, receipt, byte-check and selection rows.
Composite foreign keys connect exact scope, store, generation, digest, length
and version. Writer leases cannot be deleted; a trigger rejects changing their
scope, store, run identity or fence out of order. The web role cannot read any
of the six tables. Its future shared lookup needs a qualified entitlement adapter
and a separately reviewed grant. The worker role is trusted; submitted Lean
code has no database connection.

The database integration tests use an isolated schema and a fake exact-version
provider. They test competing writer leases and selections, repeated receipt
and selection calls, cross-scope and cross-store refusals, expiry and fencing,
invalid evidence links and database grants. No real provider, library-run
scheduler or API route calls this ledger. Provider retention, actual version
receipts, write-once dispatch transport, restart adoption and bounded cleanup
remain qualification gates.

## Held S3 transport

The pinned `object_store` 0.14.2 client cannot use its ordinary HTTP defaults for
one-use allocation writes. In `src/aws/mod.rs`, ordinary `put_opts` marks the
PUT idempotent. A retry cap of zero exhausts the loop in
`src/client/retry.rs` immediately and disables the streamed GET resume in
`src/client/get.rs`. It does not disable redirects or transport retries in
the default connector: `src/client/mod.rs` builds reqwest without setting
those policies.

The held adapter uses a dedicated `AmazonS3Builder::new`, with explicit
trusted endpoint, bucket, signing region, scope and credentials. Its store
identity binds the normalized endpoint, bucket, region and exact-version
policy. It reads no environment credentials, metadata service or proxy.
It accepts only an HTTPS origin, without an additional path, user information,
query or fragment (loopback HTTP exists only in unit tests). The adapter
cannot construct a key outside its resolved scope or use another store ID.
The access key ID has a bounded ASCII credential-field syntax. A session
token must be a bounded visible ASCII HTTP header value; malformed
credentials never reach the pinned signer's header construction. Signed
authorization and token headers are marked sensitive before transport,
without changing their signed bytes.

The custom connector installs the already locked reqwest 0.13.5 client with
redirects and retries disabled. HTTP/1 is forced and the idle pool is disabled.
The locked hyper-util 0.1.21 legacy client's canceled-send retry in
`src/client/legacy/client.rs` requires a reused connection; there is no reused
connection in this client. These properties are version-specific and must be
rechecked on a dependency upgrade. The lock file adds a direct reference to
the existing reqwest version, rather than a new dependency version.

The initial transport refuses any artifact over 16 MiB before reading its
source. It buffers at most one such input, checks the bounded stream to EOF
and issues one ordinary PUT to its fresh allocated key. There is no multipart
completion, conditional PUT, retry, lookup after an uncertain response or
larger-upload fallback. A complete HTTP 200 response with exactly one
non-null provider version header and an empty response body yields a candidate
receipt. Other statuses, incomplete responses, duplicate or ambiguous version
headers and nonempty PUT response bodies fail.

A GET carries only the exact signed `versionId` query. HTTP 200 must carry
one actual matching version header and one content length equal to the
descriptor. Partial responses, content ranges and any encoding other than
one identity header or no encoding header fail.
The library's location metadata comes from the requested path; it is not an
independent assertion by the provider. The signed request path, exact response
version and size, full bounded stream at EOF and independent SHA-256 check
together establish the byte evidence. No HEAD, listing, current-key read or
body retry is permitted. Error response bodies are dropped without buffering.

Local HTTP tests use dummy signing credentials and record the complete requests.
They test exact PUT/GET paths and version query, zero-byte objects, scope and
store identity, size and malformed input refusals, ambiguous write status and
lost response, redirects, malformed receipts, and mismatched or interrupted
readback without retries. They do not qualify any real provider, credential
scope, bucket configuration, version retention or cost. Finite-lifetime and
allocation-scoped writer credentials, bounded aggregate resources, eventual
larger streaming transport and actual provider qualification remain held.
No live code constructs this adapter.
