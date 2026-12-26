# REST API

Everything the site shows is JSON under `https://qedsquare.com/api/v1`. Reads need no key. The OpenAPI 3.1
document is served at `/api/openapi.json`. Its schemas are generated from the types the handlers
serialize (`crates/qed-web/src/responses.rs`). `crates/qed-web/tests/site.rs` fails when the
document and the router disagree, and `crates/qed-web/tests/openapi.rs` fails when an answer of a
seeded server does not fit its schema, or when an example below stops running or prints other
fields. The examples were run against a development server seeded with `qed-seed`, so their
verdicts are fixtures and their URLs start with `http://127.0.0.1:8791`.

## Endpoints

| Request | Returns |
| --- | --- |
| `GET /api/v1/theorems` | Listed theorems. `q` searches names and words; `field` and `status` filter; `sort`, `first_verified_after` and `verified_after` order and narrow a list; `limit` (1 to 100) and `cursor` page |
| `GET /api/v1/theorems/{project}/{name}` | One theorem: statement, type and statement hashes, docstring (the author's), axioms, each kernel's verdict and whether it counted, environment, runs, dependencies |
| `GET /api/v1/theorems/by-path/{path}` | The same theorem, by its page's `path` without the leading `/`, such as `leanprover-community/mathlib4/Nat.Prime.two_le`. Every theorem in a response carries `path` next to `url` |
| `GET /api/v1/statements/find`, `POST /api/v1/statements/find` | Whether a statement has been proved already: exact matches by statement hash and type hash. From a statement's text, candidates only: theorems with the same shape once the name, bound variable names and notation are set aside, close statements with a score from 0 to 1, and statements that read as its negation. QED compares text and does not elaborate. `limit` is 1 to 50 |
| `GET /api/v1/modules/{key}` | One module record: a compiled Lean module that a QED run built and every counted kernel of that run replayed, with its status, the date of that run, the verification and attestation that built it, and `compiled.url`. Optional `verification_id` reads one exact record. |
| `POST /api/v1/modules/find` | The same record, looked up by what its key is made from: `environment`, `module`, `source_sha256`, `imports` and, optionally, `lean_sha256` and `environment_image` |
| `GET /api/v1/modules/{key}/compiled` | The compiled module's bytes; `X-QED-SHA256` is their SHA-256 |
| `GET /api/v1/verifications/{id}` | One run: subject, environment, kernels, steps, attestation, log entry, signed head, witnesses, and its `files`. A build step that used a module an earlier run compiled has `reused_from` |
| `GET /api/v1/verifications/{id}/steps/{n}/log` | One step's log as text; `X-QED-Log-Truncated` says whether QED kept all of it |
| `GET /api/v1/verifications/{id}/files/{name}` | A file of a run: `spec.json` (what the run checked) and `environment.json` (the toolchain, packages, images and kernels it used, read from its sealed attestation: each kernel's command, version and binary hash as it ran), which a witness needs, or a submitted pair's `Challenge.lean` and `Solution.lean`. A pair read from a repository links its files at the commit in the theorem's `pair_files` |
| `GET /api/v1/log/head` | The newest signed head, the signed message, whether the signature checks out, the Rekor entry |
| `GET /api/v1/log/entries` | Entries after `after`, oldest first, up to 1,000 at a time |
| `GET /api/v1/log/entries/{seq}` | One entry with its attestation hash and the hash of the entry before it |
| `GET /api/v1/fields` | Field and area ids with counts |
| `GET /api/v1/toolchains` | The Lean releases QED checks, the kernels that decide each verdict, and the releases people asked for. Each has a `state` (`serving`, `onboarding`, `requested`, `dormant`, `unsupported`), `accounts_asking` and `accounts_needed`. A release is wanted (`onboarding`) at `wanted_at_accounts` distinct accounts that asked within `window_days`; an account counts when its identity is at least `min_account_age_days` old. A `requested` or `unsupported` string is listed once one such account asked |
| `GET /api/v1/suggest?q=` | What to offer while someone types: searches that complete `q`, theorems whose Lean name matches, fields, and statement search when `q` reads as a Lean statement. Fast enough for every key press |
| `GET /api/v1/accounts/{handle}` | A profile: a QED account (`kind: account`) or a GitHub owner with verified results (`github_owner`). The fields the owner wrote (`biography`, `affiliation`, `location`, `website`, `orcid`; their words, not a verdict), `followers`, `following`, the counts `verified`, `conditional` and `uses`, `last_checked`, `pinned` results (each in the shape of a theorem list's items, with `status`, `first_verified_at` and `last_verified_at`), `avatar_url`, `canonical_url`, `joined` (accounts) and `claimed_by` (the account that claimed a GitHub owner, which stays `github_owner`). `404` when there is no such account or owner |
| `PUT /api/v1/account/profile` | Edit your own profile. Needs a QED access token. Send all five text fields (`biography` up to 160 characters, `affiliation` 100, `location` 60, `website` one https address, `orcid` with a correct check digit); an empty string clears one. `422` names the field and saves nothing. Answers with the saved profile. Access tokens have no scopes: any `qed_` token that can push drafts can also write the profile of its account |
| `GET /api/v1/account/limits` | Your account's limits and what it used. Needs a QED access token or a verification credential (`qedv_`). `plan` is `default` for every account unless QED's operator moved it; each limit in `limits` has `limit`, `from` (`plan`, or `account` when the operator set it for you) and `used` (null where QED does not count it yet, and for the batch limits without batch access). MCP: `get_account_limits`. `batch_access` says whether the account holds a verification client grant ([Limits](#paging-limits-and-browsers)) |
| `GET /api/v1/feed?tab=&after=` | What changed, newest first, 20 events to a page: results first verified (`count` is exact up to 10,000, then `more_than`; `first` holds the newest two in the shape of a theorem list's items, with `status` and run dates), projects checked again, new followers. `tab=all` (default) needs no token; `tab=following` and `tab=you` need a QED access token and answer `401` without one. Pass `next_cursor` as `after` for the next page |
| `POST /api/v1/witness-runs` | A signed witness run (`qed.witness-run/v1`). `201` with the agreement; `422 unknown_witness` (the error's `next` says how to register a key) or `refused`; `409 duplicate` |
| `GET /api/v1/status` | Database, queue, workers, candidates, the newest signed head, and `library_replays`: the record of the replay of each library image QED replayed until ADR 0058 removed it (ADR 0048), with the image's `basis` (`given` or `replayed`), its roots by state under the current kernels, whether a set is sealed, up to ten roots that have not passed with their attempts, reasons and the step evidence of their last record (each step's verdict, exit code, what ended a fault, and the memory limit of each run in the cluster), the worker's plan (`pending`, `stalled`, `stuck`, `failed` or `sealed`, roots planned and split, roots running at once, the memory of each attempt, stuck roots with why), the verify jobs held for it, and up to three earlier keys |
| `GET /api/v1/version` | The version and commit the server was built from, and the images the deployment runs |

Theorem pages also come as markdown: add `.md`, or send `Accept: text/markdown`. The whole
registry is at `/data/theorems.jsonl` and the attestation chain at `/data/log.jsonl`.
`https://qedsquare.com/connect` lists all of this for people.

## Private verification batches

A provisioned verification client has a separate, revocable `qedv_` credential with a bounded
allocation and approved environment IDs. It does not grant native publication or GitHub access.
All items are private. The caller can report contributors by provider and handle. QED stores the reported attribution
with the source reference immediately; it does not authenticate an account from that claim.
An item becomes public only when its client publishes it from a public repository that holds its
files ([Publishing batch items](#publishing-batch-items)).

| Request | Result |
| --- | --- |
| `POST /api/v1/verification-batches` | Queue a validated batch of 1–100 immutable source, pair or project requests; return `202`. Replaying the same request ID and body returns `200`. |
| `GET /api/v1/verification-batches/{id}` | Current state, verdict, timestamps, reported attribution, claim-match status and verification ID for each item. The verdict is the run's: in a library environment whose kernels replay only the run's own modules (ADR 0021), a `pass` lists only when QED takes the library image as given (the evidence's `environment.library`, ADR 0058; today `v4.33.1-fc-9097e2f9`, and `library_replays` in `GET /api/v1/status` gives each image's `basis`) or the run was recorded naming a passing replay of the library, which QED no longer runs, and the evidence's `environment.kernel_profile` says which profile ran. An item whose run QED's cluster had no room for, or that waits because the cluster has room for no run, stays `queued` with `waiting_for_room_since` and a `reason` that says what is full; the wait uses none of its `attempts`. |
| `GET /api/v1/verification-batches/{id}/items/{item}/verification` | Private sealed attestation, digest and public log link (`log_seq`, `prev`, `entry_sha256`) for a completed item. Verify the digest and follow the chain to a signed head under your pinned key before relying on inclusion. Optional `verification_id` (UUID) reads that exact finished attempt, even while the item is retrying. |
| `GET /api/v1/verification-batches/{id}/items/{item}/verification?verification_id=<uuid>&report=dependency` | Exact canonical dependency report from that finished private attempt, when it captured one. The exact verification ID is required. |

A dependency report download returns the as-stored canonical JSON bytes (up to 32 MiB) as
`application/octet-stream` with `X-QED-SHA256`, exact `Content-Length`, and `Cache-Control: private, no-store`.
QED checks the report against the owner's sealed attempt before returning bytes. A report that is
missing, unreadable or inconsistent with the sealed evidence returns `404`. A completed or
incomplete trial report is evidence of that attempt, not a new verdict. The default evidence
response remains JSON. One report download at a time is permitted per web process.

### Check a private batch

Use a verification-client token for `v4.33.1-fc-9097e2f9` in a private file. Pin the Ed25519
public key independently of the server you are testing. Put the base64 encoding of the 32 key
bytes in a file and set `PUBLIC_KEY_FILE` to its path. Run from a trusted QED checkout.

```sh
umask 077
cargo build --locked --no-default-features -p qed-core --example check_log_inclusion --target-dir target
export QED_GATE_LOG_PUBLIC_KEY_FILE="$PUBLIC_KEY_FILE"
python3 scripts/benchmark-verification-batch.py --smoke --token-file "$TOKEN_FILE" --out smoke.json
```

This submits two private fixtures and publishes neither. The good proof must pass both counted kernels.
The other must fail the statement comparison. The script checks the exact attempt's seal, source hashes,
Lean and package revisions and library image. It waits for a signed head covering both attempts, which
can take an hour. The default `--timeout` of 7,200 seconds includes queueing and the wait for the head.
The client reads the public log without credentials and checks both entries, every intervening link
and the head signature with the pinned key. It fails if more than 4,096 entries are needed.
The private report keeps the signed head and entries in `log_inclusion.proof`, the verified key
fingerprint and each attempt's `evidence.log_entry`. These establish inclusion under the supplied
key. They give no throughput measurement or independent assurance about who controls that key.

For a timing benchmark without the signed log check, replace `--smoke` with
`--baseline attempts.json --batch pairs.json` and use a new
output file. The baseline must describe 100 independently observed attempts, including every exclusion.
Both modes limit each private response to 16 MiB. They read `GET /api/v1/account/limits`
before submitting, check the remaining hourly item and byte
budgets and split requests to fit the free in-flight allowance. Another client may consume it in the meantime.
The output file holds the complete attestations with owner-only permissions. Console output contains only
aggregate counts, timings and smoke verdicts. A timeout or failure after submission leaves a private
`.incomplete.json` report beside the intended output.

### Publishing batch items

A client publishes the pairs of its batch that passed as requested, from the public GitHub
repository and commit that hold their files (ADR 0045):

| Request | Result |
| --- | --- |
| `POST /api/v1/verification-batches/{id}/publish` | Record the items for publication and return the batch status, `202`. A repeat changes nothing and returns `200`. |
| `POST /api/v1/verification-batches/{id}/withdraw` | Withdraw published items at their source's request, with a reason kept off public pages; `202`, or `200` for a repeat. |

```json
{"source": {"repository": "https://github.com/<owner>/<repo>",
            "commit": "<the full 40-character commit>"},
 "items": ["proof-1", "proof-2"]}
```

A client can read, publish or withdraw only items covered by its current environment grant.
Without `items`, QED publishes each item that passed as requested and is still covered by the current grant. QED then checks the
repository at that commit once, for every item that names it: the commit must be on a branch or
tag, the root must have a licence QED recognises and, if it has a notice file, a notice QED can
show, and each challenge file and the solution file must sit at its path with the same bytes (QED
compares git blob ids it computes from the item's sealed inputs with those of the commit's trees).
QED then publishes the item's own private verification: a public verification carries the same
sealed attestation, and a log entry seals a publication record that binds the attestation's
SHA-256 to the repository, the commit and each file's blob id (`GET /api/v1/verifications/{id}`
shows it as `publication`). Nothing runs again. The theorem is listed under the repository's
project, with the repository, commit, licence and notice on the page, and the reported
contributors as reported credit. A reported GitHub login is claimed when its owner signs in to QED
with GitHub. The client owns nothing it published. The attestation's subject still names the
batch's source, `verification-requests`, and the item's private id.

Each item of the batch status has `publication`: null until requested, then `state`, `reason`,
`message`, `repository`, `commit`, `requested_at`, `licence`, `theorem` and `verification_id`.
An item has one publication in progress or done at a time; one refused at a source may be
published again from another. A source refused because GitHub did not show the repository or the
commit (`repository_not_found`, `repository_moved`, `commit_not_found`,
`commit_not_on_branch_or_tag`) is checked again when a client asks for it again.

| `state` | Meaning |
| --- | --- |
| `checking_source` | QED has not compared the item with the repository yet |
| `source_unavailable` | QED could not read the repository at that commit; publish again to retry |
| `source_refused` | `reason` is `repository_not_found`, `repository_moved`, `commit_not_found`, `commit_not_on_branch_or_tag`, `licence_unrecognised`, `notice_unreadable`, `repository_too_large`, `file_missing`, `file_differs` or `inputs_differ`, and `message` says which file or why; publish it from another source, or, for the first four, publish it again to have QED check again |
| `waiting` | `library_replay_required`: the item's run took the library's compiled modules as given, and its record names neither QED's decision to take that library as given nor a replay of it (ADR 0021, ADR 0058). A run recorded before ADR 0058 waits this way, and QED does not run it again. Where QED takes the environment's library as given, submit the item again in a new batch and publish the new item; the `message` says so. In any other library environment nothing ends the wait, since QED no longer replays libraries |
| `not_listable` | The item's pass lists nothing under the listing rules (`reason` is its status), its run reused a module another private run compiled (`private_module_reused`), or the source asked for its theorem to be withdrawn (`withdrawn`) |
| `published` | QED lists the theorem at `theorem`; `verification_id` is the public verification |
| `not_listed` | QED published the verification, and a later run of the same files took the listing back; `reason` is the theorem's status |
| `withdrawing`, `withdrawn` | The source asked for a withdrawal |

A withdrawal hides the theorem once every client that published the same files withdrew them.

| Status | Code | When |
| --- | --- | --- |
| `400` | `bad_request` | The source or item list is malformed, or names a key the batch lacks |
| `401` | `verification_authentication_required` | No current `qedv_` credential |
| `404` | `not_found` | The batch is another client's |
| `409` | `publication_not_eligible` | A named item did not finish, did not pass, passed with another polarity or is no pair; the message names it |
| `409` | `publication_source_conflict` | An item was already requested from another repository or commit |
| `409` | `publication_missing` | A withdrawal names an item that was never requested |

```sh
qed publish --batch <batch-id> --repository https://github.com/<owner>/<repo> --commit <sha> --json
```

Use the generated OpenAPI schema. Batch JSON uses `qed.verification-batch/v1` with a client UUID,
items, an explicit environment ID and an input per item. A same-name pair checks exactly one
theorem per item so the sealed target identifies the complete comparison. Each pair file is limited to 512 KiB,
with an 8 MiB decoded-source and 10 MiB JSON body budget across one batch. Quotas count jobs and bytes across replicas,
including queued and running items. `429` carries `Retry-After`; a changed body under the same
request ID returns `409`. A fault is not a rejection. Poll batch status without resubmitting work.

```sh
qed submit --batch requests.json --json
qed status --batch <batch-id> --json
```

Only a granted account can send batches. The operator grants access with
`qed-worker issue-verification-token`, an existing identity UUID and approved `--environment` IDs.
The batch limits are the account's: `batch_items_per_hour`, `batch_bytes_per_hour` and
`batch_items_in_flight` (`GET /api/v1/account/limits`), 100, 100 MiB and 10 by default. They apply
to granted accounts only. Raising one is a separate step, `qed-worker limits set`
(docs/operations.md, "Limits per account"); `--items-per-hour`, `--in-flight` and
`--bytes-per-hour` on the grant set the same three, and a grant without them keeps what the account
has. `--out` normally creates a new mode-0600 file. When running the command
through a distroless worker's authenticated non-TTY exec connection, the operator may explicitly
use `--out -` and redirect stdout into a new owner-only file on the client machine. Never pass
`-t`, print the token, send it to an automation log, or overwrite an existing credential file.
The credential ID (not the token) is written to stderr; revoke it with
`qed-worker revoke-verification-token <id>` when the allocation is no longer needed.
Issue credentials only once every replica and the worker have converged on the compatible
admission release and its migrations, including during rollbacks.

## Checked Lean packages

Public dependency lookup requires a pinned source commit and toolchain manifest digest.
`GET /api/v1/packages/resolve`
takes `repository` (canonical HTTPS repository key without the scheme), `commit` (40 lowercase
hexadecimal digits), `subdirectory` (empty for the root), `toolchain_manifest_sha256`, optional
`build_profile_sha256` and optional `limit` (1 to 64). The profile filter is exact and applies
before the result limit. Each admission names its exact build profile, manifest, Lake transport,
finished run, attestation and signed log inclusion. An empty `admissions` array is a registry miss.
When `ambiguous` is true, choose exact coordinates before fetching. `has_more` means more matching
admissions exist than were returned.

| Endpoint | Result |
| --- | --- |
| `GET /api/v1/packages/{manifest}/{transport}/objects/{kind}` | Exact immutable object bytes |
| `GET /api/v1/packages/{manifest}/{transport}/lake/revisions/{scope}/{file}` | Stock Lake revision mapping (`file` is the full Git commit plus `.jsonl`) |
| `GET /api/v1/packages/{manifest}/{transport}/lake/artifacts/{scope}/{file}` | Stock Lake archive (`file` is its 16-digit lowercase Lake content hash plus `.art`) |

Use the manifest's package name for Lake's scope, and the returned `revision_endpoint` and
`artifact_endpoint` as service prefixes. They are bound to the exact manifest and transport.
The Lake hash is an index inside these coordinates. It does not replace the independently checked
SHA-256 identity or the signed verification.

Object kinds and the exact query fields each accepts:

| Kind | Query fields |
| --- | --- |
| `manifest`, `source_tree`, `toolchain_manifest`, `build_profile`, `transport`, `mapping` | none |
| `file` | `path` from the manifest |
| `module_view` | `module` |
| `archive` | `input_hash`, `lake_hash` (16 lowercase hexadecimal digits each) |
| `coverage`, `synthetic_root` | `verification_id`, `attestation_sha256` |
| `coverage_view` | `verification_id`, `attestation_sha256`, `observer` (lean or lean4lean), `target` |

The service checks the full object's immutable provider version, length and SHA-256 before sending.
Every successful object answer carries `X-QED-SHA256` and `Content-Length`. There is no range or
provider redirect. Delivery is available only while the exact signed public admission and current
source policy permit it; responses are marked `no-store`. A missing, disabled or busy service
does not establish a proof verdict. Rebuild the pinned dependency from source on a miss.
Verify the manifest, transport, coverage and public log evidence independently for use as checked
dependencies. Stock Lake by itself does not do that verification.

## Drafts and published revisions

Draft endpoints use a QED access token, made in `/settings`, in the Authorization header.
Published revisions have a public source download and evidence link.

| Endpoint | Result |
| --- | --- |
| `POST /api/v1/native/projects/{project}/drafts` | Queue verification of a private revision (`202`). A repeated upload returns the existing draft (`200`). A revision QED already verified under the current verifier, as yours or in public, is answered at once from that verification (`201`): the draft's `reused_from` names it with its attestation digest and date, and the draft has no run of its own. `?fresh=true` (CLI: `qed push --fresh`) runs it anyway, and gives an answered draft its own run. A release needs a draft's own run (`409 reused_verification` otherwise). An answered draft whose verification is later superseded runs on its own. See docs/verification.md, "Identical inputs". |
| `GET /api/v1/native/drafts/{id}` | Read your draft status and its current verification, or the earlier one that answered it (`reused_from`). |
| `GET /api/v1/native/drafts/{id}/events` | Follow your draft as server-sent events: a `draft` event with what the status answers, at once and on each change, until the draft is verified, failed, a fault, skipped, new or parked, the token is revoked or expires, or the site restarts (30 minutes at most). An account follows at most 4 drafts at once: one more answers `429` `too_many_streams`, and `503` when the site follows as many as it can. Poll the status meanwhile. |
| `GET /api/v1/native/drafts/{id}/runs/{run}` | Read the steps of an exact run. |
| `POST /api/v1/native/drafts/{id}/publish` | Publish the passing verification selected by `verification_id`. |
| `GET /api/v1/native/search?q=proof` | Search published theorems by Lean name or words in the statement or the account. Each result links to its exact release. If `capped` is true, narrow the query to find other matches. |
| `GET /api/v1/native/releases/{id}` | Read the published source, theorem results and attestation. |
| `GET /api/v1/native/releases/{id}/theorems/{name}` | Explore the exact Lean statement and the other published theorems in that revision that it uses or is used by. |

## Checks of what you compiled

QED verifies; it does not have to compile. A client that compiled its module itself sends the
module's delta export (`lake env qed-export --delta Module`, `qed.delta-export/v1`,
`docs/export-format.md`), and QED's counted kernels check the exact declarations in it
(ADR 0056). Pages show the source as you sent it and never say that QED compiled it. Everything
here is off unless QED takes checks in the environment: until then every request answers `403`
`export_checks_off`, with the compile path above as its next step, and nothing is recorded.
`qed push --check FILE.lean` does all of it from your Lake project.

These endpoints take a QED access token (`qed_…`) or a verification client credential
(`qedv_…`). While checks are off, the reads answer `export_checks_off` too, and the MCP server does
not list `check_export`, `get_check` or `get_check_verification`.

Limits per account, in the database (`account_limits`), the same for every account until QED's
owner raises one account's; `GET /api/v1/account/limits` shows yours:

| Limit | Default |
| --- | --- |
| Check requests (`POST /api/v1/checks`, `check_export`): `check_requests_per_minute` | 600 a minute |
| Every request with a token, reads and uploads included: `api_requests_per_minute` | 600 a minute, counted apart from check requests; an account not raised past it also counts against its address's 600 reads a minute |
| Upload bytes: `upload_bytes_per_day` | 1 GiB a day (`upload_budget`): exports uploaded, each check's source the first time the account sends it, and uploads QED stopped reading |
| Uploads at once to one site process: `export_uploads_at_once` | 1 |

An upload waits up to 5 s for one of the account's slots and one of the process's; a slot still
busy then answers `429` `uploads_busy`, with `Retry-After` the seconds until the upload in its way
likely ends. Send it again then (`qed push --check` waits the longer of that and its own backoff).
An upload takes at most 120 s and sends at least 256 KiB in every 5 s. Every upload that records
no export counts against the day's bytes: one QED stops reading because it does not keep that pace
(`408` `upload_too_slow`, `upload_timeout`) or breaks off counts its `Content-Length`, or 16 MiB
without one, and one QED reads and refuses (a limit, the budget, a SHA-256 other than its address)
counts the bytes it read. An upload QED fails to stage, store or record (`503`) counts nothing. An account never streams all of a site process's uploads at once: at most
one less, whatever its `export_uploads_at_once`. Uploads that start at once each read against what
was left when they started, so an account can pass its day's bytes by what those hold, at most 16
MiB for each of its uploads at once on each site process; its next upload then answers
`upload_budget`. An upload that no check used is forgotten after 7 days.

If QED cannot store a check's source, it returns `503` with `Retry-After`. Retry the same
request with the same key or batch request ID. Earlier items in the batch keep their checks.

| Endpoint | Result |
| --- | --- |
| `PUT /api/v1/exports/{sha256}` | Upload an export, the body as `qed-export` wrote it, under the SHA-256 of its bytes. QED reads it as it arrives and stops at the first limit: 16 MiB (`export_too_large`), 1 MiB a line (`export_line_too_long`), 20,000 new declarations (`too_many_declarations`), 256 imports (`too_many_imports`). A compiled file is never taken (`compiled_file_refused`). An account uploads the same bytes once: again answers `200` and reads nothing. |
| `GET /api/v1/exports/{sha256}` | Whether this account uploaded the export, and what QED found in it. |
| `POST /api/v1/checks` | Check an uploaded export: `environment`, `export_sha256`, `module`, `source` (shown only, at most 256 KiB), `namespace`, registry `imports` by hash, and for a pair `target` with `expected_names`, or for a challenge `statements`. The namespace's first part is your account's name, and no other account may hold it (`namespace_not_owned`). `module` is the module the export's header names (`module_mismatch`). A pair's `target` entry is a statement entry your account may see (`target_unknown`, `target_not_statement`). Send an `Idempotency-Key` header (1 to 128 visible characters, kept 7 days) to send a request again safely: the same key and request answer the check it made with `200`; another request with the key answers `idempotency_key_reused`, and one still being made `409` `check_in_progress`. The export with its registry closure stays within 16 MiB, 20,000 declarations and 256 registry modules (`closure_too_large`). Each counted kernel gets 30 s of CPU unless `kernel_time` is `batch`. An account has 4 checks in flight unless QED's owner set another cap (`export_checks_in_flight`); one more is `queued` for 60 s, then ends with `in_flight_cap`, unless QED's cluster has no room for the account's checks, when it keeps its place. A batch item of kind `export` is not held by the cap. Every check is private until ADR 0056's Work 9, whatever `visibility` it names. |
| `GET /api/v1/checks` | Your checks, newest first; `state`, `cursor` and `limit` filter and page them. |
| `GET /api/v1/checks/{id}` | One check: `queued`, `started`, or `ended` with its `outcome` (`pass`, `fail`, `fault`, `refused`, `in_flight_cap`, `reused`) and `verification_id`. Once it ended, `registry_module` is the registry module its run made (`module_sha256`, what a later check names in `imports`, with `lean_module`, `namespace`, `visibility` and `entry_count`), or null when it registered nothing, and `entries` lists that module's entries in order, each with its `entry_sha256` (`qed.entry/v1`, what a pair's `target` names), its `names` (the main one first), `kind` and `statement`. The list of checks and a batch's status list at most 256 entries a check; read the check for the rest. |
| `GET /api/v1/checks/{id}/events` | Follow a check as server-sent `check` events until it ends. |
| `GET /api/v1/checks/{id}/verification` | Your private check’s own sealed attestation and log entry. Use its check id, including for a batch item. |

The response carries `check_id`, `verification_id`, `attestation`, `attestation_sha256`,
`log_seq`, `entry_sha256` and `prev`. Check the seal, compare the exact inputs and claim to
your request and follow the log from that entry to a signed head before relying on the result.
A successful read can return a failure or a fault. Only a passing claim gives a positive result.
The credential must cover the check’s account and environment. If the grant narrows, check
lists and batch status omit items outside it. A stream ends when its grant no longer covers the
check. Missing, inaccessible and
unsealed checks all answer 404. A reused answer has no seal of its own. Use `fresh` when you need
a new run. If QED cannot validate a record it returns 503. Private records stay off the public
verification route.

Many checks go as items of `kind: "export"` of `POST /api/v1/verification-batches`, each naming an
export its client uploaded. Batch items run on the batch path and wait their turn. A batch is
refused whole if any item is over a limit, binds names in another account's namespace, or names
an export the client did not upload; the batch status lists each check under `checks`. Sending the
same batch request again, even twice at once, makes each item's check once. Retry a pending
item with the original batch request. After seven days the hourly sweep closes an abandoned
item with `batch_item_expired`. Upload its export again and submit it in a new batch.

## Search and read

```console
$ curl -s 'http://127.0.0.1:8791/api/v1/theorems?q=infinitely+many+primes&limit=2' \
    | jq -c '{total, matched, next_cursor, items: [.items[] | {name, project, status, kernels_accepted, verification: .verification.id}]}'
{"total":3,"matched":"every word","next_cursor":"czozLjEzNjIwODM3MDA0MjI1MTRfMmFlZGY0MjMtNTBiOS00OWYwLWI2ZDAtYTI1ZDFiODdiOTQ2","items":[{"name":"Nat.exists_infinite_primes","project":"mathlib","status":"verified","kernels_accepted":6,"verification":"52d8d982-74f9-4294-bc01-b56434898ce4"},{"name":"Nat.not_bddAbove_setOfPred_prime","project":"mathlib","status":"verified","kernels_accepted":6,"verification":"52d8d982-74f9-4294-bc01-b56434898ce4"}]}

$ curl -s 'http://127.0.0.1:8791/api/v1/theorems?q=quadratc+reciprocity&limit=1' \
    | jq -c '{total, matched, corrected_query, items: [.items[] | .name]}'
{"total":2,"matched":"every word","corrected_query":"quadratic reciprocity","items":["legendreSym.quadratic_reciprocity"]}

$ curl -s 'http://127.0.0.1:8791/api/v1/suggest?q=quadratic+re' \
    | jq -c '{completions: [.completions[].q], theorems: [.theorems[].name]}'
{"completions":["quadratic reciprocity"],"theorems":["legendreSym.quadratic_reciprocity","legendreSym.quadratic_reciprocity_one_mod_four"]}

$ curl -s http://127.0.0.1:8791/api/v1/theorems/mathlib/Nat.exists_infinite_primes \
    | jq '{name, status, statement, axioms, kernels: [.kernel_verdicts[] | "\(.name): \(.verdict)\(if .counts then "" else " (advisory)" end)"], last_verified_at}'
{
  "name": "Nat.exists_infinite_primes",
  "status": "verified",
  "statement": "theorem Nat.exists_infinite_primes (n : ℕ) : ∃ p, n ≤ p ∧ Nat.Prime p",
  "axioms": [
    "propext",
    "Classical.choice",
    "Quot.sound"
  ],
  "kernels": [
    "Lean default: accepted",
    "Lean paranoid: accepted",
    "nanoda: accepted",
    "lean4lean: accepted",
    "con-leche: accepted",
    "con-ron: accepted"
  ],
  "last_verified_at": "2026-12-01T22:40:00Z"
}
```

`q` matches the start of a Lean name and the words of names, docstrings and statements. Symbols
and plain words also match the tokens Lean names use for them: `≤`, `<=` and `less than or equal`
find `le`; `∣` and `divides` find `dvd`; `square root` finds `sqrt`. A word also matches its plain
stem (`primes`, `prime`). In a query of several words, filler such as `the` and `of` is not
required. `"Quoted words"` must stand next to each other, and `-word` leaves out theorems with the
word. When no theorem matches every word, QED searches again with misspelt words corrected to
words the registry uses and names that query in `corrected_query`; `as_typed=true` turns this
off. Then `matched` says whether the theorems found match every word or only some.

`kernel_verdicts` has one item per kernel of the run, with `counts: false` for an advisory kernel.
Which kernels count depends on the Lean version: all six on Lean 4.36 and later; Lean 4.33.1's own
kernel and lean4lean on Lean 4.33.1, where the five Lean 4.36 kernels run as advisory kernels. A
Lean 4.33.1 run therefore has seven items: Lean 4.33.1's kernel takes the "Lean default" place, and
Lean 4.36's own kernel follows the six as "Lean default 4.36". `kernels_advisory` counts every
advisory kernel that ran.

Every theorem record carries `status` and the date of the run behind it, and a `note` that QED checked
the Lean statement and nothing about its informal meaning.

`polarity` says what a record proves. `disproof` means QED verified that the statement `name`
refers to does not hold: `statement` is its negation, `theorem QED.disproof : ¬…`, and `status`
is the status of that disproof. Report such a record as "a disproof of `name`", never as `name`
verified. `proof` (a pair) or null (a project's theorem) means the record proves `statement`.
Every search item and record also has `summary`, one sentence that says what QED verified and
when, with the disproof and any extra axioms named.

## Has this been proved already?

```console
$ curl -s -X POST http://127.0.0.1:8791/api/v1/statements/find -H 'content-type: application/json' \
    -d '{"statement": "theorem t (n : ℕ) : ∃ p, n ≤ p ∧ Nat.Prime p"}' \
    | jq -c '{answer, exact: [.exact[] | .name], similar: [.similar[:2][] | {name, match}]}'
{"answer":"No exact match. QED found verified theorems with a similar statement: see similar. QED compared the text, not the types, so each may state something else. Read each statement and check it in Lean before you rely on it.","exact":[],"similar":[{"name":"Nat.exists_infinite_primes","match":"same_shape"},{"name":"QedExamples.even_or_odd","match":"similar_statement"}]}
```

Only a hash match is exact. A statement's text gives candidates: QED does not elaborate it, and
the text leaves out types that Lean infers, such as the type of a numeral or of a binder Lean
prints without one. So a candidate can state something else. Read its statement and check it in
Lean, for example that `example : <your statement> := <its name>` is accepted, before you rely on
it.

The statement may come with or without `theorem name`, attributes and its proof. Binders before
the colon and `∀` binders, `ℕ` and `Nat`, ASCII connectives such as `/\` and `->`, brackets that
Lean's precedences make redundant, such as `(m * n) % 2` and `p ∨ (¬p)`, and the names of bound
variables do not count; binder types and the brackets around a premise do. Lean's own `#check` forms are read as well: a leading
`Name :`, field notation such as `(l ++ m).length` and `[1, 2, 3].length`, `max` and `min`, and a
coercion `↑n` without its target. QED stores each statement as Lean prints it
(`∀ (n : Nat), n + 0 = n`) and looks the input's shape up in an index, so short statements such as
`theorem t (n : ℕ) : n + 0 = n` are found as well as long ones.

`similar` lists verified theorems with a similar statement. Those with `"match": "same_shape"` have
the same text once the theorem name, the names of bound variables and notation are set aside,
binder types included, and come first. Those with `"match": "similar_statement"` have a `score` from
0 to 1. A statement that differs only where one side leaves a binder type out, such as
`∃ n, n > 5` and `∃ n : ℕ, n > 5`, is among them and never `same_shape`.

`negations` lists verified theorems whose statement reads as the negation of yours, or yours as
the negation of theirs, each with `"match": "negated_shape"`. A pair's disproof there has
`"polarity": "disproof"`. These are candidates too: a binder type the stored text leaves out never
counts as yours, and neither list says anything about your statement until Lean has checked it.

`statement_sha256` or `type_sha256` instead of `statement` looks up a hash directly; a match there
is in `exact` with `"match": "statement_sha256"` or `"match": "type_sha256"`, and the answer
starts with "Yes". With candidates only, it starts with "No exact match". A hash that matches
nothing answers "No match. QED lists no verified theorem with this hash." A statement that nests
brackets, `¬` and binders more than 400 levels deep is not compared (`parsed: false`). A `limit`
outside 1 to 50, or a statement longer than 20,000 bytes, is refused with `bad_request`. QED
compares text only with verified statements of up to 20,000 bytes too, so a theorem with a longer
statement is found here by its hashes only, and by its name in search. The site asks the same at
`/search?mode=statement`, and the MCP tool is `find_statement`.

## Module records

A pair's challenge modules are compiled one at a time. When a QED run compiled a module and every
counted kernel of that run replayed it, QED records the compiled module under a key (ADR 0023).
A later run with the same inputs may reuse the record. Its own export and kernel replay steps use
the reused module if they run. Read the result of each step to see what it checked. A listed
statement comes from that run's own export. The build step names the earlier attestation in
`reused_from`, and the run page says "Reused from attestation".

The key is the SHA-256 of the RFC 8785 canonical JSON of `schema` (`qed.module-key/v1`),
`environment`, `environment_image` (the library image in the run's `environment.json`, under
`images.environment`, or `""`), `lean_sha256` (the `lean` tool's SHA-256 there), `module`,
`source_sha256` and `imports`: the compiled SHA-256 of each module compiled before it in the same
run, in build order. A run records each key in its build step's `module_key`. With `jq`:

```sh
jq -cjS -n '{schema: "qed.module-key/v1", environment: $e, environment_image: $i, lean_sha256: $l,
  module: $m, source_sha256: $s, imports: []}' --arg e "$ENV" --arg i "$IMAGE" --arg l "$LEAN" \
  --arg m "$MODULE" --arg s "$SRC" | sha256sum
```

```console
$ curl -s -X POST http://127.0.0.1:8791/api/v1/modules/find -H 'content-type: application/json' \
    -d '{"environment": "v4.33.1-0df444a3", "module": "OMAStatements.Fixture", "source_sha256": "66ae78a7c7dbbf1120453399c1c88af8a88a81121b1e09d8e8a2c5c323912b63", "imports": []}' \
    | jq -c '{key, status: .module.status, finished_at: .module.verification.finished_at, compiled: .module.compiled.sha256, step: .module.verification.step}'
{"key":"bdd152043304d3b0f45616c988d6368b594fe5e68a44fc5be4b6a4c559b7894d","status":"kernels_accepted","finished_at":"2026-12-02T10:16:43Z","compiled":"b012143b4ec7f2d3a2caacd1cd9ac14463e5d4c073478f0e2773efff2d3eaf84","step":"build:challenge:OMAStatements.Fixture"}

$ curl -s http://127.0.0.1:8791/api/v1/modules/bdd152043304d3b0f45616c988d6368b594fe5e68a44fc5be4b6a4c559b7894d \
    | jq -c '{module, environment, visibility, verification: .verification.result}'
{"module":"OMAStatements.Fixture","environment":"v4.33.1-0df444a3","visibility":"public","verification":"pass"}
```

`status` says what the kernels did and nothing more: `kernels_accepted` when every counted kernel
of the run accepted the module and they meet the kernel count of QED's listing rule, and
`unchecked` when they replayed it on top of a library whose record names neither QED's decision to
take it as given (ADR 0058) nor a replay by the same kernels (ADR 0021, ADR 0048), or were fewer
than the rule needs. A module is
a building block for theorems. It may declare axioms or contain `sorry`, as a statement module
does, and neither status says otherwise. `verification.finished_at` is the date of the run behind
the record, and `verification.result` that run's own result; its kernels accepted the module
whatever the result. Without `lean_sha256` or `environment_image`, `find` matches a record of any
`lean` build or library image of the environment. A key may be sent in capitals. A miss answers
`200` with `module: null` and an `answer` that says so. An environment QED does not have answers
`422 unknown_environment`, so that a typo is not taken for a miss.

`GET /api/v1/modules/{key}` and `GET /api/v1/modules/{key}/compiled` both take optional
`verification_id` (UUID). Without it they prefer the public record, else the client's own.
With it they read only the named record if the request may see it, or get `404` without
falling back to another record of the key. The metadata names that verification, attestation,
and its exact `compiled.url`, even when another run records the same key. The compiled endpoint
streams the file as stored, uncompressed, and checks it
against its SHA-256 as it goes: a file that does not match ends in an error before its last
chunk. `HEAD` answers with its size and reads nothing. The `ETag` is the SHA-256, quoted. One byte
range resumes a download: `Range: bytes=1048576-` with `If-Range` set to the `ETag` answers `206`
with those bytes, unchecked, since a part cannot be checked against the whole's SHA-256. Check the
whole file against `X-QED-SHA256`. Several ranges, or an `If-Range` that does not match, get the
whole file; a range that starts past the end answers `416`. A server sends at most 16 files at
once (`503` beyond that) and 2 to one client, an IPv4 address or an IPv6 /64
(`429 too_many_downloads`), each with `Retry-After`. A download that stalls for 60 seconds, or
runs for 15 minutes, ends with an error, and a connection whose client takes nothing for 60
seconds is closed. A client slower than about 75 KB/s cannot fetch a 64 MiB file in 15 minutes;
it resumes with a range. A record whose file is missing from storage answers `500 missing_file`.

A private verification's module records are seen only by the verification client that requested it:
send its credential (`Authorization: Bearer qedv_…`). A private record's `verification.api_url` is
the batch item's evidence with `verification_id` set to the verification that built the module,
which the same credential reads even when another attempt has run. Any other request reads public
modules, and a private module of another client answers `404`, as a missing one does. A credential that is not
current answers `401`. `POST /api/v1/modules/find` counts against the read limit. The MCP tools
are `find_module` and `get_module`.

## A run and its logs

`$ID` is a verification id, here the run of the `qed-dev-examples` fixture. Every list item carries
one as `verification.id`.

```console
$ ID=$(curl -s 'http://127.0.0.1:8791/api/v1/theorems/qed-dev-examples/QedExamples.add_comm%27' | jq -r '.verification.id')
$ curl -s http://127.0.0.1:8791/api/v1/verifications/$ID \
    | jq -c '{result, steps: [.steps[] | {index, name, status, exit_code, seconds}][4:7]}'
{"result":"pass","steps":[{"index":5,"name":"Kernel: Lean default","status":"passed","exit_code":0,"seconds":0.696},{"index":6,"name":"Kernel: Lean paranoid","status":"passed","exit_code":0,"seconds":104.527},{"index":7,"name":"Kernel: nanoda","status":"passed","exit_code":0,"seconds":64.786}]}

$ curl -s http://127.0.0.1:8791/api/v1/verifications/$ID/steps/7/log
$ nanoda_bin nanoda.json
Checked 59994 declarations with no typechecker errors, 1 pretty printer errors: [
    "Unable to print axioms",
]
[exit 0 after 64.79 s]
```

The attestation's digest is SHA-256 over its canonical JSON without the `attestation_sha256`
field. With `jq` that is:

```console
$ curl -s http://127.0.0.1:8791/api/v1/verifications/$ID | jq -cjS '.attestation | del(.attestation_sha256)' | sha256sum
89cba2afe562e7dd1fe2ee03ef29ecc333f5454935d9272fe51993847796f5a2  -
$ curl -s http://127.0.0.1:8791/api/v1/verifications/$ID | jq -r .attestation_sha256
89cba2afe562e7dd1fe2ee03ef29ecc333f5454935d9272fe51993847796f5a2
```

## The log

```console
$ curl -s http://127.0.0.1:8791/api/v1/log/head | jq '{seq, key_id, signature_valid, signed_message, rekor}'
{
  "seq": 16,
  "key_id": "dev-fixture-1",
  "signature_valid": true,
  "signed_message": "qed-log-head/v1\n16\n5f4283d1c85cdc6a21b62107e815b11a5a265633222d72c9e1ade580ed370f75",
  "rekor": null
}
```

`GET /api/v1/log/head` gives the newest signed head and `/log/key.pem` the keys that sign it.
An entry's hash is SHA-256 of `{"attestation_sha256":…,"prev":…,"seq":…}` with sorted keys and no
whitespace, so anyone can walk `GET /api/v1/log/entries` and recompute every link.

The theorem connections response preserves the original theorem and link statuses.
When `withdrawn` is true, a later check in the same environment withdrew the revision.
The original graph and verification date remain available for reference.

## Is QED working through its queue?

`GET /api/v1/status` counts the work of every visibility, so a queue of private batches shows too.
It gives counts and times only and names no private run.

- `runs.last_hour` and `runs.last_day` count the runs that ended in that time: `ended` with a
  result, `fault`, and `abandoned` for a run cut off without a result (its worker stopped, or lost
  the job's lease), of every visibility; `public_pass` and `public_fail` count public runs only,
  so the counts say nothing of how a private batch went. `runs.running` counts the runs under
  way, and `runs.last_finished_at` is when the last run of any visibility ended with a result.
- `queue.verify` counts the queued verify jobs: `ready` (due now), `held` (put back while the
  library replay of their environment was pending; QED no longer replays libraries, and a worker
  that starts lets them go, ADR 0058) and `delayed` (in a backoff), in all and for
  each cost class, with `oldest_ready_since`, since when the oldest ready job of the class has
  been due. `interactive` gives `ready` and `oldest_ready_since` for the verify jobs a person waits
  for: course checks and drafts, whose priority is below zero. The rest is batch work. Checks of
  submitted exports are jobs of another kind (`export_check` in `queue.jobs`) and are not in it.
- `worker_starts` counts the worker processes that started in the last hour and day, with the
  time of each in `first_seen`. No table records a start: a worker counts from its first claim in
  the last day whose job still names it. Only the last day's claims are read, so a worker running
  since before the day counts in `last_day` too, and a worker whose claims were all put back or
  taken over is missed. A release that moves the worker or the verifier starts a new worker.
- `indexnow` says whether the site sends changed theorem pages to IndexNow, how many wait
  (counted up to 100,000) and how long the oldest has waited. A page IndexNow refuses stays
  queued, so a small `oldest_queued_seconds` while `enabled` means pages are being taken. It is
  strong evidence, not proof: a page queued again starts its wait anew, and a long ingest's pages
  arrive already some minutes old. Both counts are 0 while `enabled` is false.

Ready jobs with no run ending for hours, or many abandoned runs with worker starts between
releases, mean that QED has stopped making progress. The Production check (`scripts/check-production.sh`) reads
these fields every two hours.

## Errors

Every error is JSON with a code, a message and what to do next. The status matches the code:
`bad_request` 400, `not_found` 404, `invalid` 422, `not_supported` 422, `rate_limited` 429,
`unavailable` 503, `internal` 500. The first example below shows only the status line and the rate limit headers.

```console
$ curl -s -i http://127.0.0.1:8791/api/v1/theorems/mathlib/Nat.no_such
HTTP/1.1 404 Not Found
ratelimit-limit: 600
ratelimit-remaining: 592
ratelimit-reset: 51

{"error":{"code":"not_found","message":"QED has no theorem Nat.no_such in mathlib.","next":"Search with GET /api/v1/theorems?q=Nat.no_such. Only verified theorems have records."}}
```

## Paging, limits and browsers

- Lists return `items`, `total`, `total_is_lower_bound`, `order` and `next_cursor`; send the cursor
  back as `cursor` with the same `q` and filters. A cursor is a keyset position (a search score and
  id, or a date and id), so it stays valid while theorems are added and a deep page costs the same
  as the first. `q` takes at most 300 characters; a longer one gets 400, with a
  next step to `POST /api/v1/statements/find` for a Lean statement. With `q`, QED ranks at most
  2,000 matches by words, and up to 1,000 more that name the query's rarer constants;
  `total_is_lower_bound` is true when more match by words. Without `q`, theorems come newest first and `total` is the field's or the registry's count
  when only one of those applies, else `null`. The log uses `after` and `next_after`.
- Each list item carries `verification` (its `id`, `url` and `api_url`) and `nonstandard_axioms`,
  so that one search call says what is proved, under which axioms, and where the evidence is.
- Each client address can send 600 reads a minute and 120 witness runs an hour. A request with a
  current QED access token or verification credential also counts against its account, whatever
  its method: 600 API requests a minute, 300 MCP requests a minute and 20 new drafts an hour by
  default, the same for every account. QED's operator may raise an account's limits;
  `GET /api/v1/account/limits` (MCP: `get_account_limits`) shows yours and what you used. A
  request of an account raised above its plan counts against the account's limits and not
  against its address's reads or MCP requests; any other also counts against its address, as
  without a credential. Rate-limited responses carry
  `RateLimit-Limit`, `RateLimit-Remaining` and `RateLimit-Reset`, with the account's own limit when
  the request had a credential. A 429 adds `Retry-After`. Each server process counts the limits a
  minute on its own, so with two replicas a client can get up to twice one of those. New drafts and
  batch items are counted from what QED stored, so those hold across replicas. Authentications
  count against the address, 600 a minute: every failed one, and every successful one except a
  raised account's. Past that, the address's authentications are refused for the rest of the
  minute, a raised account's too. If QED cannot look up the account for a credential, it
  returns `429` when the address has reached its authentication limit or `503` when the
  lookup failed. Retry after the delay in `Retry-After`.
- GET answers any origin (`Access-Control-Allow-Origin: *`). POST carries no CORS headers.

