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
| `GET /api/v1/statements/find`, `POST /api/v1/statements/find` | Whether a statement has been proved already: exact matches by statement hash and type hash. From a statement's text, candidates only: theorems with the same shape once the name, bound variable names and notation are set aside, close statements with a score from 0 to 1, and statements that read as its negation. QED compares text and does not elaborate. `limit` is 1 to 50 |
| `GET /api/v1/verifications/{id}` | One run: subject, environment, kernels, steps, attestation, log entry, signed head, witnesses, and its `files` |
| `GET /api/v1/verifications/{id}/steps/{n}/log` | One step's log as text; `X-QED-Log-Truncated` says whether QED kept all of it |
| `GET /api/v1/verifications/{id}/files/{name}` | A file of a run: `spec.json` (what the run checked) and `environment.json` (the toolchain, packages, images and kernels it used, read from its sealed attestation: each kernel's command, version and binary hash as it ran), which a witness needs, or a submitted pair's `Challenge.lean` and `Solution.lean`. A pair read from a repository links its files at the commit in the theorem's `pair_files` |
| `GET /api/v1/log/head` | The newest signed head, the signed message, whether the signature checks out, the Rekor entry |
| `GET /api/v1/log/entries` | Entries after `after`, oldest first, up to 1,000 at a time |
| `GET /api/v1/log/entries/{seq}` | One entry with its attestation hash and the hash of the entry before it |
| `GET /api/v1/fields` | Field and area ids with counts |
| `GET /api/v1/suggest?q=` | What to offer while someone types: searches that complete `q`, theorems whose Lean name matches, fields, and statement search when `q` reads as a Lean statement. Fast enough for every key press |
| `POST /api/v1/witness-runs` | A signed witness run (`qed.witness-run/v1`). `201` with the agreement; `422 unknown_witness` (the error's `next` says how to register a key) or `refused`; `409 duplicate` |
| `GET /api/v1/status` | Database, queue, workers, candidates and the newest signed head |
| `GET /api/v1/version` | The version and commit the server was built from, and the images the deployment runs |

Theorem pages also come as markdown: add `.md`, or send `Accept: text/markdown`. The whole
registry is at `/data/theorems.jsonl` and the attestation chain at `/data/log.jsonl`.
`https://qedsquare.com/connect` lists all of this for people.

## Private verification batches

A provisioned verification client has a separate, revocable `qedv_` credential with a bounded
allocation and approved environment IDs. It does not grant native publication or GitHub access.
All items are private. The caller can report contributors by provider and handle. QED stores the reported attribution
with the source reference immediately; it does not authenticate an account from that claim.
The private pilot does not yet publish these results.

| Request | Result |
| --- | --- |
| `POST /api/v1/verification-batches` | Queue a validated batch of 1–100 immutable source, pair or project requests; return `202`. Replaying the same request ID and body returns `200`. |
| `GET /api/v1/verification-batches/{id}` | Current state, verdict, timestamps, reported attribution, claim-match status and verification ID for each item. The verdict is the run's: in a library environment whose kernels replay only the run's own modules (ADR 0021), a `pass` lists nothing until a run names a passing replay of the library, and the evidence's `environment.kernel_profile` says which profile ran. An item whose run QED's cluster had no room for, or that waits because the cluster has room for no run, stays `queued` with `waiting_for_room_since` and a `reason` that says what is full; the wait uses none of its `attempts`. |
| `GET /api/v1/verification-batches/{id}/items/{item}/verification` | Private sealed attestation and digest for a completed item. |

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

The operator issues a bounded credential with `qed-worker issue-verification-token`, an existing
identity UUID, approved `--environment` IDs, and `--items-per-hour`, `--in-flight`,
`--bytes-per-hour` limits. `--out` normally creates a new mode-0600 file. When running the command
through a distroless worker's authenticated non-TTY exec connection, the operator may explicitly
use `--out -` and redirect stdout into a new owner-only file on the client machine. Never pass
`-t`, print the token, send it to an automation log, or overwrite an existing credential file.
The credential ID (not the token) is written to stderr; revoke it with
`qed-worker revoke-verification-token <id>` when the allocation is no longer needed.
Issue credentials only once every replica and the worker have converged on the compatible
admission release and its migrations, including during rollbacks.

## Drafts and published revisions

Draft endpoints use a QED access token, made in `/settings`, in the Authorization header.
Published revisions have a public source download and evidence link.

| Endpoint | Result |
| --- | --- |
| `POST /api/v1/native/projects/{project}/drafts` | Queue verification of a private revision. A repeated upload returns the existing draft. |
| `GET /api/v1/native/drafts/{id}` | Read your draft status and its current verification. |
| `GET /api/v1/native/drafts/{id}/runs/{run}` | Read the steps of an exact run. |
| `POST /api/v1/native/drafts/{id}/publish` | Publish the passing verification selected by `verification_id`. |
| `GET /api/v1/native/search?q=proof` | Search published theorems by Lean name or words in the statement or the account. Each result links to its exact release. If `capped` is true, narrow the query to find other matches. |
| `GET /api/v1/native/releases/{id}` | Read the published source, theorem results and attestation. |
| `GET /api/v1/native/releases/{id}/theorems/{name}` | Explore the exact Lean statement and the other published theorems in that revision that it uses or is used by. |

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
outside 1 to 50 is refused with `bad_request`. The site asks the same at `/search?mode=statement`,
and the MCP tool is `find_statement`.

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
  as the first. With `q`, QED ranks at most 2,000 matches; `total_is_lower_bound` is true when more
  match. Without `q`, theorems come newest first and `total` is the field's or the registry's count
  when only one of those applies, else `null`. The log uses `after` and `next_after`.
- Each list item carries `verification` (its `id`, `url` and `api_url`) and `nonstandard_axioms`,
  so that one search call says what is proved, under which axioms, and where the evidence is.
- Each client address can send 600 reads a minute and 120 witness runs an hour. Each account can
  upload 20 drafts an hour. Rate-limited responses carry `RateLimit-Limit`, `RateLimit-Remaining`
  and `RateLimit-Reset`. A 429 adds `Retry-After`. Each server process counts
  on its own, so with two replicas a client can get up to twice a limit.
- GET answers any origin (`Access-Control-Allow-Origin: *`). POST carries no CORS headers.

