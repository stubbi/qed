# 0017 Verification requests from independent clients

Status: proposed, 6 Dec 2026.

## Context

A client may discover hundreds of proofs in another repository or catalogue. It needs to
request independent verification without publishing a project of its own for each proof.
The native draft API is for private author-owned revisions. It accepts one standalone Lean
file. The worker already understands pinned project revisions and statement/solution pairs
(`qed-verify::spec`), and the registry already distinguishes accounts and externally claimed
identities ([ADR 0013](0013-accounts-and-attribution.md)). Reuse those concepts.

QED does not monitor external pull requests on behalf of integrations and does not merge
them. A client discovers inputs and handles updates to its source. QED verifies immutable
inputs, records the evidence and returns a verdict. A client may use the API or the CLI.

## Public contract

Add two authenticated resources under `/api/v1`:

| Request | Response |
| --- | --- |
| `POST /verification-batches` | Accept 1 to 100 requests; return `202`, batch ID and item IDs |
| `GET /verification-batches/{id}` | Bounded list of the same items with their current state and evidence links |

One request is a batch of one. A batch has a client-generated UUID `request_id`, and each
item has a unique `key` chosen by the client. Reusing the request ID with identical inputs
returns the original batch and its current state. Reusing it with different input returns
`409`. The batch belongs to the current authenticated account. A read from any other
account returns `404`. It contains no credential, arbitrary command or worker setting.

The request body has a versioned schema generated from shared request types. Accept only
explicitly supported kinds, with the same semantics as the verifier:

- `source`: the existing portable `qed.source/v1` revision with its verified content digest.
- `pair`: an ordered list of challenge modules, the solution module, a named target and
  named result in the solution. Support the same-name comparison and disproof cases
  through the existing verifier, with an explicit target and claim polarity. Each module
  gives its exact UTF-8 source and Lean module name; validate names, paths, limits and
  uniqueness before queueing. Do not accept compiled modules, custom execution commands,
  ad hoc kernel settings or an unbounded dependency graph.
- `project`: a supported public repository, a full immutable commit hash, an optional
  project-relative Lake directory and, when needed, the paths of comparator declarations.
  QED fetches and checks the revision under its existing fetch policy. No branch name,
  local path, arbitrary download URL or supplied Git credentials.

A pair names a qualified environment by its public environment ID. Its descriptor fixes
Lean, package commits and the environment digest. The service rejects an unknown or
unqualified environment; it must not silently use core in place of a requested library.
An environment discovery resource lists stable IDs, toolchain and dependency revision
metadata only. It does not reveal infrastructure settings. Source and project verification
use the existing exact-toolchain and manifest checks.

Prefer one small JSON body over a new upload protocol. The initial limits are 100 items,
256 KiB per source file, 16 challenge files per pair and 8 MiB total decoded source per batch.
Limit HTTP body size before decoding. Return a field-specific error or `413` for an over-size
batch. Reject unknown fields so typos do not silently change the mathematical claim. The
client can split a larger collection into independently retryable batches.

## Attribution

A request records the submitter (the authenticated QED account), source provenance and the
contributor as separate roles. A request may include a structured origin reference. It
must not contain a free-form claimed author ID, QED account ID or a right to publish on
another person's behalf.

For GitHub PR provenance, accept the base repository, PR number, exact head commit and
relative proof file path. QED independently resolves read-only public evidence for the
PR: repository identity, PR author numeric ID, observed head and the submitted file at
that immutable head. The source's proof bytes must match the verified input. Do not trust
an observer's supplied username or commit authorship display string. A PR author receives
credit for the submission, not necessarily sole mathematical authorship. A bot or unknown
contributor is labelled as such. A renamed GitHub handle does not change the numeric ID.

Source lookup is bounded and only uses the existing supported provider hosts. It is a
read-only provenance adapter, not a webhook subscription or GitHub installation. A source
reference for an older PR revision whose head cannot be established from trusted evidence
remains `unconfirmed`; do not silently substitute the latest head. No external identity is
credited until the immutable proof and provider evidence agree. The verification may still
run privately when provenance is missing, unavailable or unconfirmed; its evidence states
that fact independently of the mathematical verdict. Allow a retry of the attribution
lookup without re-running valid mathematics. Cache resolved immutable evidence, and use
provider backoff and shared quotas for metadata requests.

Store resolved credits against `external_accounts` and their evidence, not against the
observer's account. When a contributor signs in later, link to the same external account
using the existing claim flow. Source evidence and role remain immutable; a later handle
change updates presentation, not identity or proof history. A person who has not registered
can have an unclaimed identity. No email-address or display-name matching.

## Queue and visibility

Reuse the worker job queue, verifier and attestation format. Admission writes the batch,
immutable request items and their jobs in one transaction. A batch is not a single large
verification: each item gets an independent verdict, fault handling and evidence. A bulk
client cannot select worker CPU, priority, kernel profile, retries or override the verifier's
limits. Use existing job lease and fenced verdict publication. Group work by compatible
qualified environment behind the queue, not in the API ([ADR 0016](0016-warm-verifier-pools.md)).

Deduplicate retries within the submitting account. The content identity includes exact
inputs and qualified environment digest; a different source head is a different request.
A cached verification must remain attributable to its original run and input digest.
Do not allow one client's private inputs, status or evidence to leak through deduplication.
Existing candidate and verification visibility checks continue to apply.

The first implementation only verifies privately, including benchmarks. A separate explicit
publication operation can later use a proven public-source licence, independently confirmed
contributor evidence and a passing exact verification. It must not grant the observer
ownership of the contributor's identity or their projects. No automatic publication or
third-party repository mutation is implied by submitting a batch. Published results use
normal QED theorem and attestation URLs.

Keep batch upload and polling separate from ordinary API reads. Use a scoped, revocable
integration credential; per-account job, in-flight and byte limits are durable and shared
across web replicas. Limits apply to items, not just requests, and retries that return the
same batch do not consume new execution quota. Start with a small default allocation and
an operator-approved higher allocation for integrations; no undocumented unlimited route.
Return `429` with `Retry-After` for quota or queue saturation. Fair scheduling and capacity
limits keep ordinary users' work moving during large imports. Never enqueue past the
configured limits and do not claim success when only some items were saved.

The status response echoes the client key, item ID, state (`queued`, `running`, `finished`),
verdict (`pass`, `fail`, `fault`, or absent until terminal), reason code, timestamps for
acceptance, start and completion, the selected environment, provenance status, and an
owner-scoped evidence link. A final `fault` is not a failed proof; retries are visible.
The response is bounded by the maximum batch size. It need not return source bytes or
internal node/pod names. Expose exact run detail through an authenticated owner-scoped
resource built on the same run types as the native draft API, and no new public log format.

## CLI

Keep `qed import`, `qed push`, `qed check`, `qed status` and `qed publish` with their current
semantics. Add:

```sh
qed submit --batch requests.json --json
qed status --batch <id> --json
```

`qed submit` accepts one request or the same batch envelope (file or `-` for standard input).
The CLI reuses the existing server origin and `--token-file` / `QED_TOKEN` handling. It does
not execute the input. JSON output contains the same names and identifiers as the API;
progress goes to standard error. Repeated submission retains the original request ID. A
client may poll status with bounded backoff and respect `Retry-After` rather than creating
new jobs. Provide a single example and a generated OpenAPI request/response schema. The
observer, not the QED CLI, provides repository-specific discovery and submission preparation.

## Qualification and benchmark

1. Test request schema, bounds, token scoping, idempotency under concurrent requests, quota
   accounting, ownership, provenance mismatch and renamed accounts, private evidence, per-item
   faults and retries, and equivalence to the existing verifier for the same inputs.
2. Run the API and CLI against a production-like queue and qualified environment, then the
   same authenticated private path on production. Confirm request-to-verdict timestamps and
   the corresponding sealed evidence. Do not publish the benchmark proofs or act on source PRs.
3. Choose 100 completed individual proof-check workflow attempts from an external public
   repository before seeing QED timings. Pin the runs, attempts, head commits, statements,
   dependencies, verdicts and author records. Preserve failed checks and report incompatible
   inputs separately. Do not select only short proofs or successful runs. Use the exact source
   proof and checker policy; if a semantic transformation is required, record it and test that
   it preserves the claim. Qualified dependency environment and actual verdict comparison are
   prerequisites for a paired result. Do not count a skipped or cached verdict as a fresh check.
4. Compare GitHub run creation to job start (queue), job start to completion (execution), and
   creation to completion. Compare QED accepted request to start, start to final verdict, and
   acceptance to verdict, plus the whole 100-item batch completion time. Report p50 and p95,
   throughput, faults, mismatches, CPU time, warm/cold hits and cost per completed verification.
   Record deployment and environment digests, times and concurrency. First run ordinary cold
   traffic, then a measured warm cohort under the same constraints. Keep evidence links and
   a machine-readable table of all 100 pairs. A missing datum remains missing. No speedup is
   reported until independently measured; do not compare a weaker proof policy as though
   it were equivalent.

## Consequences

The API is independent of any source catalogue, merge bot or Git provider. It adds only
one submission resource and its status lifecycle to the core product. Attribution and
publication do not determine a verification verdict. The worker and existing queue retain
control of execution. A source-specific observer can live outside this repository and
send many requests through the same contract.
