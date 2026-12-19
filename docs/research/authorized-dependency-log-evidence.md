# Exact scoped dependency log evidence (held)

These held read adapters use the existing module registry, repository
projects, sealed runs and signed log. No verifier, worker, API, MCP, schema, privilege or public
listing changes. It has no caller in a running service.

## Existing records and access

`db::modules::find(Lookup::KeyVerification)` names an exact module
record. It scopes the record by owner. Its separate `attestation`
helper takes a verification ID, with no independent scope check.
Do not compose those two reads to authorize this evidence.

The worker records the sealed verification, appends its log entry
and finishes its run in one transaction. It records the module
record afterward (ADR 0023). The verification's and run's
`owner_id` columns are not populated on this writer path. The private
module row names the candidate owner. The private batch also binds
that owner, candidate, and job. Existing batch evidence reads use
that relationship. Ownership comes from QED's trusted authorization
and database records, not from the attestation signature.

The held adapter requires all of the module key, exact verification
ID and sealed attestation digest. A trusted caller supplies either
a previously authenticated and resolved verification-client owner
or the public scope. The exact SQL row must be:

- Public in the module, verification and finished run, and public
  in any linked candidate, build or project. Neither the candidate
  nor the run's job may be linked to a private batch. The two
  links are checked independently because their foreign keys do
  not establish a pairing. A private batch does not become
  public through this path.
- Private in the module, verification, candidate and finished run,
  with the same supplied owner on the module, candidate and batch,
  and the same batch item job on the finished run. Any populated
  verification or run owner must agree. The batch job is done.

Both branches require the recorded QED runner and passing result on
the verification and matching finished run, with matching candidate,
environment, kind and subject identity. The selected verification
and module must name the same attestation digest. Missing, inaccessible
or ineligible records produce the same absent result. Other private
native-source records are outside this initial read path. The SQL
does not infer authority from a UUID supplied by a request; the caller
must resolve a currently authorized identity before calling it.

## Public repository projects

`public_project_log_evidence` names an exact verification ID and sealed
digest without a v1 module key. The candidate must be a public repository
build and the candidate and build must identify the same public project.
The build, verification and matching finished QED run must also be public.
The read excludes native-source candidates, verification-request candidates,
private batch associations on either the candidate or run job, and sealed
research dependency markers. Only `Subject::Project` is eligible.

The exact sealed source name and external ID must match the candidate. The
HTTPS repository identity and selected project directory must match the
project's recorded repository URL and canonical repository-directory key.
The full lowercase Git SHA-1 and lockfile SHA-256 must match the build;
missing historical pins are ineligible evidence for this adapter. The
sealed environment identity, toolchain file, toolchain and package map must
agree with the recorded build and environment. The repository verifier records
the actual fetched HEAD, toolchain file, manifest digest and optional path in
`fetch:source`. Exactly one successful counted Fetch step must carry those
same values; the requested subject alone is insufficient. The check is conservative:
historical rows whose mutable registry bindings have changed are refused.
The source/path and environment fields selected from SQL are bounded before
transfer. The environment package map is limited to 1 MiB of JSON text.

Both readers share the exact signed log projection, matching-run predicate,
typed seal check and inclusion verifier. The public project adapter is held
for the prospective package admission coordinator; it does not select a
preferred/current build or establish coverage of exact artifact parts.

## Exact evidence

One bounded SQL statement reads the authorized row, its exact log
entry, the nearest covering signed head (ascending sequence, no
fallback), and only the dense suffix's sequence and hash fields.
The materialized, separately indexable public and owner key
ranges each select at most one module row before joining evidence.
The exact authorized row is the input to the subsequent log reads. One MVCC snapshot keeps the scope and evidence selection
consistent without a pooled transaction or extra database
round trips. The caller uses QED's statement-timeout-configured
database pool, and the reader does not retry or change coordinates.
No other verification ID, owner, result, subject, log
body or attestation is selected into the suffix; these chain
digests are already published in the existing log.

An initial 4 MiB limit on PostgreSQL's attestation JSON text is
applied before transfer. This is a retrieval bound, not a limit on
what QED can verify. SQL selects only the prescribed-width digest,
signature and key-ID strings and checks the range before collecting
at most 4096 suffix rows. It keeps malformed nearest-head rows as
invalid evidence rather than filtering them out in favor of a later
head. These bounds are policy for this held adapter, not measured
production latency or limits on the size of QED's log. The server
may still need to examine a stored JSON value to measure its size.

The reader checks exact typed JSON round-trip, schema, attestation
seal, named digest, QED operation and run UUID, passing result and
the result implied by the sealed steps, environment, subject
kind and subject hash. The displayed steps in `read::runs::steps` may come from
`run_steps`; this reader uses only the sealed attestation's steps.
The round-trip rejects unknown fields rather than silently
omitting them from the seal check. It requires the target
entry's digest to match the verification. It then calls the
bounded signed inclusion verifier with the complete ordered dense
suffix. Missing entry, missing signature, wrong key, malformed
digest, gap, mismatch or bound failure returns no evidence.

The verifying key is pinned by the trusted caller. The adapter
does not load a key from the same database and call that trust.
It does not infer current key authority, newest head, prefix
consistency, fork freedom or Rekor inclusion. Do not silently
skip an invalid nearest covering head. An unsigned entry must
wait for a legitimate signed head before this read succeeds.
The caller's key selection and rotation policy remains external.

A successful value retains the exact verification ID, immutable typed
attestation, full suffix and verified inclusion locator. The module reader
also retains its module key and scope at read time. It is not serializable
as a public response or a transferable authorization token. Keep it
within its authorized scope, and resolve access again for any later
request.

## Remaining gate

This adapter retrieves a genuine sealed passing QED verification
and verifies inclusion under a supplied trusted key. A repository project
attestation alone does not identify the complete tracked source tree, exact
compiled package parts or per-view checker coverage. The registry module key
remains a locator, not proof that a particular compiled
view or checker was covered. An old `unchecked` module record may
locate this evidence. The sealed v3 result and the existence of a
module record cannot establish the module-view identities in
`module-view-check-identity.md`, the exact compiled parts, the
effective checker invocation/coverage, independent check roles or
signed step-log binding. Required evidence must be captured,
qualified and matched separately. Do not derive a proof pass,
declaration listing, dependency admission or carry-over permission
from this reader.

The future owner-authorized public/worker adapter may share this
read path after independent review, actual per-view evidence
capture, trusted key distribution, and hosted private-pilot
qualification. The initial caps and nearest-head availability
must be measured before enabling reuse.
