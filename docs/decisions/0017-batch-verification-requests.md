# 0017 Verification requests from independent clients

Status: proposed, 6 Dec 2026. Amended by [ADR 0045](0045-publish-verified-batch-items.md) on 13
Dec 2026: the publication operation publishes an item's own private verification. A public
verification carries its sealed attestation, and a log entry seals a record that binds it to the
public repository and commit holding the same files; the private rows stay as they are.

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

Add a batch resource and a private evidence subresource under `/api/v1`:

| Request | Response |
| --- | --- |
| `POST /verification-batches` | Accept 1 to 100 requests; return `202`, batch ID and item IDs |
| `GET /verification-batches/{id}` | Bounded list of the same items with their current state and verification IDs |
| `GET /verification-batches/{id}/items/{item}/verification` | The exact sealed evidence of a completed item |

One request is a batch of one. A batch has a client-generated UUID `request_id`, and each
item has a unique `key` chosen by the client. Reusing the request ID with identical inputs
returns the original batch and its current state. Reusing it with different input returns
`409`. The batch belongs to the current authenticated account. A read from any other
account returns `404`. It contains no credential, arbitrary command or worker setting.

The request body has a versioned schema generated from shared request types. Accept only
explicitly supported kinds, with the same semantics as the verifier:

- `source`: the existing portable `qed.source/v1` revision with its verified content digest.
- `pair`: an ordered list of challenge modules, the solution source, a named target and
  named result in the solution. Support one theorem per same-name comparison and disproof cases
  through the existing verifier, with an explicit target and claim polarity. Each challenge module
  gives its exact UTF-8 source and Lean module name; the server names the solution module. Validate names, paths, limits and
  uniqueness before queueing. Do not accept compiled modules, custom execution commands,
  ad hoc kernel settings or an unbounded dependency graph.
- `project`: a supported public repository, a full immutable commit hash, an optional
  project-relative Lake directory and, when needed, the paths of comparator declarations.
  QED fetches and checks the revision under its existing fetch policy. No branch name,
  local path, arbitrary download URL or supplied Git credentials.

A pair names a qualified environment by its public environment ID. Its descriptor fixes
Lean, package commits and the environment digest. The service rejects an unknown or
unqualified environment; it must not silently use core in place of a requested library.
The private pilot provisions environment IDs through the operator. An environment discovery resource can later list stable IDs, toolchain and dependency revision metadata only. Source and project verification
use the existing exact-toolchain and manifest checks.

Prefer one small JSON body over a new upload protocol. The initial limits are 100 items,
512 KiB per pair file (standalone source retains its 256 KiB limit), 16 challenge files per pair and 8 MiB total decoded source per batch.
Limit HTTP body size before decoding. Return a field-specific error or `413` for an over-size
batch. Reject unknown fields so typos do not silently change the mathematical claim. The
client can split a larger collection into independently retryable batches.

## Attribution

A request records the submitter (the authenticated QED account), source provenance and the
contributors as separate roles. The caller may supply a structured source reference and up to
16 reported contributors as `{"provider":"github","handle":"alice"}` records. QED accepts
these credits as reported immediately. No provider lookup is required to queue or verify a
proof. The source reference may name a public repository, PR number, exact head and proof path.
Other provider names can be stored without a GitHub-specific integration.

A reported handle does not authenticate its owner. Do not accept a QED account ID or confer
account access or ownership from a submission. Preserve the reporting client, immutable source
reference and reported handle so mistaken credits can be corrected and their source is visible.
When a person registers, use the existing claim flow to link the provider identity under the
applicable identity policy. GitHub login matching is case-insensitive. If a handle changes or is
reassigned, retain the historical credit and its provenance rather than silently linking it to a
new person. Proof verification and publication status remain independent of identity claiming.

No observer needs a GitHub App installation on the source repository. QED neither writes to the
repository nor depends on a provider API being available during verification. A source may be
reported by multiple observers; neither report is a second mathematical verdict.

## Queue and visibility

Reuse the worker job queue, verifier and attestation format. Admission writes the batch,
immutable request items and their jobs in one transaction. A batch is not a single large
verification: each item gets an independent verdict, fault handling and evidence. A bulk
client cannot select worker CPU, priority, kernel profile, retries or override the verifier's
limits. Use existing job lease and fenced verdict publication. Group work by compatible
qualified environment behind the queue, not in the API ([ADR 0018](0018-warm-verifier-pools.md)).

Deduplicate retries within the submitting account. The content identity includes exact
inputs and qualified environment digest; a different source head is a different request.
A cached verification must remain attributable to its original run and input digest.
Do not allow one client's private inputs, status or evidence to leak through deduplication.
Existing candidate and verification visibility checks continue to apply.

The first implementation only verifies privately, including benchmarks. A separate explicit
publication operation can later use a proven public-source licence, reported contributor attribution and a passing exact verification. It must not grant the observer
ownership of the contributor's identity or their projects. No publication in the private pilot or
third-party repository mutation is implied by submitting a batch. Published results use
normal QED theorem and attestation URLs. ADR 0045 is that operation: it publishes the passing
private verification itself, by adding a public verification that carries its attestation, and
never runs the item again.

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
acceptance, start and completion, the selected environment, reported contributor attribution, source reference, expected and actual pair polarity, claim-match status and an owner-scoped evidence link. A final `fault` is not a failed proof; retries are visible.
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

`qed submit` accepts the batch envelope, including a single-item batch (file or `-` for standard input).
The CLI reuses the existing server origin and `--token-file` / `QED_TOKEN` handling. It does
not execute the input. JSON output contains the same names and identifiers as the API;
progress goes to standard error. Repeated submission retains the original request ID. A
client may poll status with bounded backoff and respect `Retry-After` rather than creating
new jobs. Provide a single example and a generated OpenAPI request/response schema. The
observer, not the QED CLI, provides repository-specific discovery and submission preparation.

## Qualification and benchmark

1. Test request schema, bounds, token scoping, idempotency under concurrent requests, quota
   accounting, ownership, reported attribution and account claiming, private evidence, per-item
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
   The benchmark client reads the observer's independent 100-row manifest. Each row records an
   immutable source run/job, and either an exclusion reason or the ordered file roles, modules,
   paths, byte lengths and hashes, comparison, pinned Lean build and package revisions, and
   hashes of the source workflow, checker, dependency manifest and checker policy. Only qualified
   rows enter the batch. Every sealed result must match that manifest, including theorem and
   environment. The observer must establish the manifest from the job's immutable checkout and
   actual checker, not regenerate it from the QED request. A mismatch stops the comparison.
4. Compare GitHub run creation to job start (queue), job start to completion (execution), and
   creation to completion. Compare QED accepted request to start, start to final verdict, and
   acceptance to verdict, plus the whole cohort completion time. The client records each HTTP POST
   round trip, monotonic elapsed time to each first terminal status and all evidence retrieval.
   Partition a large cohort into bounded requests without waiting for each request's verification;
   record partition IDs and per-request/burst times. Report p50 and p95,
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
