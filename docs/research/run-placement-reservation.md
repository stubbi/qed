# Run placement reservation implementation contract

Status: prototype only, 8 Dec 2026. Follows the proposed ADR 0040 (#203).
The pure allocator and affinity construction are not connected to dispatch.
`QED_RUN_PLACEMENT_CANARY` parses up to three distinct exact
`environment-id:library-digest:pair-fingerprint` tuples, separated by commas.
An unset value or `off` leaves the worker unchanged. A populated allowlist is
rejected until the durable adapter and restart qualification exist. No other
canary selector depends on this one.

## Why the adapter is a separate change

At 84663aa the worker has one replica with a Recreate deployment in Cloud.
That is not a durable fence on external requests. The transaction advisory
lock in `jobs::claim_within` protects aggregate quota admission. The job lease
and `jobs::lock_running` protect recording the result. Lease loss is observed
asynchronously while a pipeline can still run. Neither records a Job allocation
before a Kubernetes create request. An old worker can submit a previously
allocated Job after its DB lease changes, or lose the response to a create
that actually succeeds.

`Cluster::the_pod` chooses a Pod by the Job name label. Reservation allocation
needs exact Job and controller Pod identity. `labelled` lists Jobs and PVCs;
`run_pods` is a quota view that excludes terminal Pods. Neither proves drain.
`finish` and the reaper request deletion; the existing Job delete propagation
is Background. A successful delete request does not prove a Job or Pod cannot
execute. The current startup does not reconcile reservations before taking
jobs. A process-local map cannot repair these gaps.

## Durable state

Use additive Postgres migrations and the existing worker role. No Node access,
extra service, new privileged agent or persistent anchor Pod is needed.
The following are proposed rows. The held partial implementation in migration
0405 is described below; the external authority and drain records remain proposed.

| Row | Fields and constraints |
| --- | --- |
| `placement_scope` | Namespace and pool primary key; current monotonically increasing writer generation, process identity, reconciliation state. Allocate or adopt only under a transaction lock on this row. |
| `placement_run` | Immutable allocation ID, run ID, scope, allocating generation, phase (initial pending, assigned, draining), assigned node or null, ambiguity flag, claim name and exact UID when known, volume create/closure state. Unique run and unique non-null reserved node per scope while retained, including draining. At most one retained reservation with unknown node and at most three retained reservations per scope. |
| `placement_grant` | Immutable never-reused grant ID, run allocation ID, allocating generation, exact unique Job name, canonical spec identity and exclusion set or required node, allocation/submission state, exact Job UID and owned Pod UID when read, submission closure and drain evidence. Unique grant and Job name. Retain detailed old grants until the run drains. |
| `placement_grant_identity` | Durable uniqueness record for every allocated grant ID and Job name. Its primary key and unique Job-name constraint survive run and grant cleanup and writer handoff. Insert in the same transaction as allocation. |
| `placement_object_identity` | Unique nonempty Kubernetes UID per scope, with immutable kind and grant identity, for every retained Job or Pod readback. Uniqueness spans both kinds and all retained grants, including retired grants in a run still draining. Record it transactionally with the matching readback. |

Store no signed URLs in reservation rows or public telemetry. Persist the
immutable allocation and trusted operation identity before preparing transfer
authorization. Before submission, bind the exact rendered Job spec's digest
and expected grant labels in a second generation-checked transition.
Canonicalize API defaulted fields consistently for exact readback; the
identity covers placement, mounts, limits and deadline. No reusable credential
is stored. Record volume allocation before creating its PVC. Use bounded transactions and retry conflicts; do not keep
a transaction open across API calls. The unique indexes are a second guard
against allocator errors, not a replacement for the scope lock. The model
retains grant-name tombstones in its durable snapshot even after full run
drain. A production adapter may instead allocate a never-repeating,
generation-qualified monotonic sequence and derive each immutable Job name
injectively from it. A counter must survive restart, archival and cleanup;
reserve its next value transactionally and fail on exhaustion. Uniqueness
restricted to the retained active rows would permit a stale grant identity
to be reused and is not sufficient.

The pure allocator models the transitions under that transaction lock. Its
proof arguments represent facts the adapter must establish; a caller cannot
treat their booleans as independent evidence. Keep pending waiters in the
existing fair admission order. A restart can requeue unallocated waiters
through the DB job queue. Retained reservations are durable. The initial
grant may proceed only if it is first, the scope is open, fewer than three
reservations remain, and no unknown or ambiguous assignment exists. Known
draining nodes are excluded as well as active nodes.

## Submission and readback

1. Before the first collector can sign URLs or make a Job, obtain the initial
   grant. Derive the unique Job name and immutable grant label from the
   allocation. Add the singleton `metadata.name NotIn` fields to every
   nonempty required node selector term; preserve all existing selectors,
   terms, preferred affinity, tolerations and runtime. Empty required terms
   stay empty. Retain warm preference only as a preference. Leave actual
   scheduling and scale-up to Kubernetes.
2. For each external create, durably record the exact grant and allocation
   generation before sending the request. Verify current writer generation,
   job ownership, grant state and enforceable remaining deadline immediately
   before submission. Recheck deadlines after waits. Never send a fresh grant
   from a stale writer. Existing ambiguous grants remain outstanding even
   after a writer loses the fence, since the old request may still succeed.
3. Read the exact named Job and its UID from the create result or authoritative
   readback. Validate its grant, run and immutable trusted spec. Accept an
   assigned Pod only with the matching Job controller UID, run and grant
   labels and nonempty `spec.nodeName`. Missing, truncated, missing-owner,
   conflicting or multiple incompatible observations cannot infer assignment.
   Do not select the first matching Pod name alone. Handle a Job that finishes
   before polling observes its Pod. Read back the exact Pod before deletion.
   The Job UID and Pod UID must each be nonempty, distinct and attributable
   to exactly one retained grant. Verify this across active and draining
   runs, and verify it again when restoring durable state. Separate unique
   constraints on Job and Pod columns would miss a UID reused across kinds;
   the shared UID identity relation or an equivalent transactional constraint
   must reject that ambiguity.
4. Commit the observed assignment atomically against all retained reservations.
   If it conflicts, drain that attempt and retain the ambiguous reservation.
   No fresh selected allocation can proceed while an actual node is uncertain.
   If it succeeds, release the unknown-assignment gate immediately. Later
   collectors, stages and retries allocate their own immutable grants and
   require that node, even when no Pod is live. They do not wait on the
   first-assignment gate.

A create result is never a verdict. A timeout, returned API error after
submission, or driver cancellation is an unresolved grant until reconciled.
Do not allocate another Job name to work around an uncertain create. If a
grant is read back, adopt only that exact Job for cleanup. A contradictory
UID or node invalidates prior drain observations; it does not replace a
reservation. While draining or reconciling, the current writer may record
passive readbacks of older grants under its current generation. A new or
contradictory Pod observation, including the reappearance of the same Pod
after its grant was retired, reopens that grant and marks the reservation
ambiguous. Retain the previous node until full drain. Do not grant new
selected placement on that stale assignment. An observed UID attributed to
two retained grants, or to both a Job and a Pod, contradicts the identity
record. Quarantine all implicated grants, reopen retired grants and mark
each affected reservation ambiguous without replacing its recorded node
or identities. A restore with duplicate or empty recorded UIDs fails closed.
An already known unretired
Pod at its exact recorded node can be observed without adopting the run
or creating new work. Keep the affected run in drain and alert.

## Closure and drain

A grant can be retired only after its submit authority has ended, every
outstanding submission is conclusively resolved, the exact Job cannot
create more Pods, and complete authoritative reads confirm its Job and
dependent Pods are gone. Never reuse its name. A granted worker might
submit it after the writer row changes. A new writer must carry forward
that immutable allocation and cannot infer submission closure from a
generation change, lease or URL expiry, process-local cancellation, a
timeout, a 404 or an accepted delete request. Even owner termination must
account for an already accepted in-flight request. If authoritative owner
termination or conclusive submission closure cannot be established with
the available interfaces, hold that grant and fail closed.

Before retiring a run, close its PVC create authority, retire every grant
and confirm there are no remaining run Jobs or Pods and the exact PVC is
absent. While deleting, keep its reserved node excluded. Use existing
namespaced get/list/delete permissions; qualify foreground Job deletion
and controller/dependent-Pod readback rather than treating Background
deletion as proof. An orphan Pod cannot be force-deleted by this worker
with its current Role; keep the reservation until authoritative drain.
A failed, partial or inconsistent list proves nothing. Keep retry,
operation and API budgets bounded, alert on stuck reconciliation, and
return typed `NoRoom` to selected jobs under ADR 0029. No accepted or
rejected proof comes from an abandoned attempt. The wait limit can end
a waiting job, never release an unresolved allocation by time alone.

After a restart, acquire a new durable scope generation, close new
selected placement, and reconcile the previous writer, every retained
allocation and namespaced labelled Job/Pod/PVC before opening. The
initial trial abandons and drains old selected attempts before opening.
Do not assume Recreate, a new process ID or an empty list establishes
that the previous writer has no in-flight requests. Qualify the actual
deployment's authoritative owner termination and submission-closure
mechanism, including partial API failures and process death. If there
is no such proof within the current interfaces, remain disabled. A
future dispatch design that needs an admission-time external fence has
to be reviewed separately; it is not authorized by this prototype.

## Integration and tests

- Add the durable adapter first. Test transaction conflict, writer handoff,
  immutable grant allocation, stale writer late create and complete drain
  against real Postgres and a fake cluster. The proof boundary must reject
  incomplete readbacks. Test restart from every durable state, not just
  clean shutdown.
- Extend the namespaced cluster port for exact grant readback and closure
  observation. Test quick completion, duplicate or conflicting Pod owners,
  missing or late UID, failed creation with a later Job, and pending
  deletion. Keep this path separate from the existing ordinary executor.
- Add trusted placement metadata to the worker's per-run policy at pair
  selection. Wait for the initial grant before signed URLs; acquire the
  gate without holding path or volume locks. Apply the same reservation
  to every collector and step, including memory retries and fallback.
  Never allow a selected run to silently move nodes.
- Preserve existing quota admission, class fairness, deadlines, room waits
  and unselected execution. In a mixed cohort, unselected Jobs can still
  land on a selected node. Do not claim pool exclusivity or hold other
  traffic to manufacture a clean result.
- Test lost node, missing assignment, typed NoRoom, cancellation before and
  after submission, late old-writer creates, full cleanup and restart.
  Assert no two selected reservations share an assigned node, no fresh
  initial submissions while an unknown grant exists, and no release on
  ambiguous drain. A complete ordinary run must retain its exact proof
  results, hashes, timing and evidence on both paths.
- Only after these tests, independent review and actual reconciliation
  qualification may a later change enable the exact allowlist. Repeat
  same-release matched serial and three distinct workload cohorts within
  the existing autoscaler cap. Use ADR 0040's throughput and latency goals.
  Report cold scale-up separately and do not raise the node minimum.

The original pure prototype had no dispatcher or migration. Neither it
nor the held ledger below is deployed; no Cloud change is proposed. Its tests cover allocation order, unknown and contradictory
assignments, cancellation, draining nodes, late objects, restart fencing
and conservative restoration. Regressions cover late Pods during drain and
after restart, invalidating prior retirement, and refusing reused grant
identities after full drain or restore. The parser and spec tests check independent
exact identity selection, bounded list size, and singleton node affinity
without broadening existing terms.

## Held Postgres grant ledger

Migration 0405 in this draft introduces the scope, retained reservation,
immutable Job grant, immutable rendered-spec digest and shared Job/Pod
UID tables. It is an additive held schema, not a dispatch adapter. It is
based on the pure model in this branch. Migration 0404 is reserved for
the independent artifact ledger; integrate that migration before any
deployment of this draft.

The scope row is the transaction lock. Initial acquisition creates a
closed scope at epoch one. Compare-and-swap writer handoff increments
the epoch by exactly one, closes the scope and marks retained runs
draining in the same transaction. A stale generation cannot append
grants, bind a spec or record an observation. Grant allocation records
the run and its unique claim name before any future external authority;
the immutable grant and Job name are never deleted. A separate
append-only row binds the exact rendered spec digest without storing
signed URLs. No method issues a submit permit or calls Kubernetes.

The initial transaction excludes every retained known node and refuses
an unknown or ambiguous assignment, more than three retained runs, or
a closed scope. Unique indexes additionally enforce one unresolved
reservation and one reservation per known node. The initial reservation
trigger locks the scope and refuses closed or stale epochs. Follow-up
grants require the existing exact node. Fair admission order remains a
requirement on the future trusted queue adapter.

The current writer may record exact Job and owned-Pod identities after
a grant is bound. A Job-only observation cannot assign its node.
A shared UID relation prevents aliasing across Job and Pod kinds and
across grants in the same scope. Contradictory readbacks quarantine all
implicated retained reservations and never replace observed nodes or
identities. A late observation can be recorded for cleanup, but cannot
adopt an old grant for new work.

The worker role cannot open a scope, release a reservation, change a
rendered spec digest, delete a grant, or delete a writer record. It can
only advance the writer or conservatively record assignment/drain
state. The trusted Ledger methods enforce generation checks; raw worker-role
DML is not an independent authenticator of the current writer or observed
objects. The future adapter must use the fenced methods. The web and signer cannot read the ledger. No method accepts a
boolean as evidence that external create authority has closed or that
a Job, Pod or PVC is gone. There is no drain-complete/release API.
A scope cannot open while any retained reservation remains.

A real scope opening will need a separately reviewed transition
after authoritative proof of closed writers, verified namespaced
objects, and confirmed external drain. No such proof is supplied by
this change, the current worker lease, or the Kubernetes Role.
A later adapter must establish exact claim UID and object/spec
readback, persist the per-operation create authority and qualify
one-use external submission/closure. Keep the configuration disabled
until then. Isolated database tests may arrange an empty open scope as
the migration owner to exercise transaction semantics; this fixture
is not available to the production worker and establishes no actual
external readiness or drain.
