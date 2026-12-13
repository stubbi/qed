# 0045: Publish verified batch items

Status: proposed, 13 Dec 2026. Builds on ADR 0017 (verification requests from independent
clients), whose "separate explicit publication operation" this is, ADR 0013 (accounts and
attribution), ADR 0021 (library environments) and ADR 0004 and 0009 (project names). It follows
the owner's decision of 13 Dec 2026 that outside sources reach QED only through the batch API
(ADR 0043, stubbi/qed#256).

## Context

A verification client submits pairs in private batches (ADR 0017). Each item is verified by the
normal pipeline, and its results stay private: the candidate, its runs and its verifications have
`visibility = 'private'`, and the log holds a private run by its hashes only.

The first client is an observer that sends the 66,000 Left to Solve proofs of
`https://github.com/lefttosolve2/open-math-agents` at commit
`44812125158ab5f428fa97e5b8f7c693a711495a`. Each item is a pair. Its challenge files sit at
`statements/<id>.lean` and `reductions/<rid>.lean`, its solution at `proofs/<id>.lean`, its
environment is `v4.33.1-fc-9097e2f9`, and its reported contributors come from the proof's header.
The items name no origin. The observer names the repository and the commit when it publishes.

Measured on 13 Dec 2026 against that commit, with git 2.43 from a sandbox outside the cluster:

| What | Result |
| --- | --- |
| `git fetch --filter=blob:none --depth=1` of the commit | 1.3 s |
| Tree objects of the commit, and the files they list | 154 trees, 149,729 files, 68,362 under `proofs/` |
| Those 154 trees as `git cat-file --batch` writes them | 8.9 MB |
| `git fetch --filter=tree:0` of every branch and tag | 7 s, 99 MB, 2,988 refs, 323,225 commits on `main` |
| The whole step's script, outside the cluster | 42 s for a pull request's head (refused: on no branch or tag), 128 s for the commit above (confirmed) |
| `LICENSE` at the root | the Apache License 2.0 |
| `NOTICE` at the root | every Lean file in `proofs/`, `reductions/` and `statements/` is under the Apache License 2.0, each proof is credited to the GitHub account in its header, and the author of a file merged before 29 Nov 2026 may ask for its removal |

What constrains the design:

- A verification is evidence. No database role may update it (ADR 0016), and 86 read queries of
  the site and the API select `visibility = 'public'`. A private verification cannot become public.
- `crates/qed-core/src/db/record.rs` is the only code that writes a verdict and the listing a
  passing run makes.
- The worker pod has no Internet egress. Only a fetch step's pod reaches the git hosts.
- A pass in `v4.33.1-fc-9097e2f9`, whose counted kernels replay only the run's own modules, lists
  nothing until the run's own attestation names a passing replay of the library (ADR 0021,
  decision 3). Nothing records such a replay yet (stubbi/qed#158).
- GitHub serves every object of a fork network through each repository's URL. Fetching a commit by
  its hash from `github.com/<owner>/<repo>` does not show that the commit is in that repository.

## Decision

### 1. The operation

`POST /api/v1/verification-batches/{id}/publish`, with the `qedv_` credential of the client that
submitted the batch:

```json
{"source": {"repository": "https://github.com/lefttosolve2/open-math-agents",
            "commit": "44812125158ab5f428fa97e5b8f7c693a711495a"},
 "items": ["proof-1", "proof-2"]}
```

- `repository` is `https://github.com/<owner>/<repo>`, without `.git` or a trailing slash. GitHub is
  the only host. `commit` is 40 lowercase hexadecimal digits. `items` names 1 to 100 distinct keys
  of the batch. Without `items`, the request covers every eligible item of the batch. Unknown
  fields are refused.
- An item is published from one source. A repeat of the same request changes nothing and answers
  `200`. A request that records at least one item answers `202`.
- The answer is the batch status that `GET /api/v1/verification-batches/{id}` returns. Each item
  carries `publication`, null until it is requested.

| Status | Code | When | Next step in the message |
| --- | --- | --- | --- |
| `400` | `bad_request` | The body is malformed, names an unknown key twice or names a key the batch lacks | Fix the field the message names |
| `401` | `verification_authentication_required` | No current `qedv_` credential | Use the batch's credential |
| `404` | `not_found` | The batch is another client's or does not exist | Use a batch this client submitted |
| `409` | `publication_not_eligible` | A named item, or with `items` omitted every item, has not finished, did not pass, did not match its requested claim, or is no pair | The message names the first such item and why |
| `409` | `publication_source_conflict` | An item was already requested from another repository or commit | Publish it from the source it was requested from |
| `429` | `verification_busy` or `rate_limited` | Too many admissions at once | Retry after `Retry-After` |

`publication` holds `state`, `reason` (a code), `message` (a sentence with the next step),
`repository`, `commit`, `requested_at`, `licence`, and, once QED lists it, `theorem` (the theorem's
path) and `verification_id` (the public run).

| `state` | Meaning |
| --- | --- |
| `checking_source` | QED has not compared the item with the repository yet |
| `source_unavailable` | QED could not read the repository at that commit after its retries. Publishing again queues another check |
| `source_refused` | The commit is on no branch or tag of the repository, a file of the item is missing there or has other bytes, or the repository has no licence QED recognises. `reason` says which |
| `waiting` | The item's pass cannot list in its environment yet. `library_replay_required`: its run took the library's compiled modules as given (ADR 0021) |
| `not_listable` | The item's pass lists nothing under the listing rules |
| `verifying` | QED queued the public run |
| `published` | The public run passed and lists the theorem |
| `not_listed` | The public run passed and listed nothing |
| `failed` | The public run failed. Its verification is public, labelled failed and never indexed |
| `withdrawing`, `withdrawn` | The source asked for the item to be withdrawn (section 6) |

### 2. Eligibility

The site checks the cheap conditions when the request arrives, with the query that already gives
an item's verdict and claim match: the item is a pair, its job finished, its latest finished
verification is a QED `pass`, and `matches_requested_claim` is true.

The worker then judges listing with the rule that already decides it, `listing::judge` over
`listing::counted_kernels` of the item's sealed private attestation and the claim's axioms. A pair
lists only as `verified`. When `listing::took_library_as_given` holds, the item is `waiting` with
`library_replay_required`, and nothing else happens. ADR 0021 is unchanged: the publication waits
for the condition that every run in that environment waits for, and continues when QED records a
passing library replay (stubbi/qed#158 adds that record and re-reads waiting publications). Any
other judgement than `verified` makes the item `not_listable`, with the judgement as its reason.

### 3. The source check

A `publish` job runs once per repository and commit (`publication_sources`) and its result serves
every item that names them. It runs one step, `fetch:publication-source`, through the executor
that runs every other step. In Kubernetes that is a pod labelled as a fetch step, the only pods
with egress to git hosts. The step runs QED's own script with the verifier image's git: hooks off,
HTTPS only, no submodules, no checkout, nothing from the repository executed. It writes:

1. the raw commit object, and every tree object of the commit (`git fetch --filter=blob:none
   --depth=1`, then `git cat-file --batch` of the root tree and of `git ls-tree -r -d`);
2. the bytes of the root licence file (`LICENSE`, `LICENSE.md`, `LICENSE.txt`, `LICENCE` or
   `COPYING`, the first that exists, at most 1 MiB) and of `NOTICE`, `NOTICE.md` or `NOTICE.txt`
   (at most 64 KiB);
3. whether the commit is in the history of the repository's branches and tags alone
   (`refs/heads/*` and `refs/tags/*`, fetched with `--filter=tree:0`). The step lists that
   history (`git rev-list --all`) and looks for the commit in the list. It never names the commit
   to git there: in a partial clone git fetches an object it lacks by its hash, and on 13 Dec 2026
   that fetched a pull request's head through the repository's URL, which would have counted it
   as the repository's.

The worker reads these files with bounded sizes and checks them without git:

- the commit object hashes to the commit asked for (`sha1("commit <n>\0" + bytes)`), and its first
  header names the root tree;
- every tree object hashes to its name, and every tree that a reachable tree names is present.
  Walking from the root gives each regular file's path and blob id. A link, a submodule, a
  duplicate or an unsafe name is recorded as such and never read as a file;
- each licence or notice file hashes to the blob id the walk gave its path;
- the licence text is one QED recognises (`qed_core::licence::recognise`: MIT, Apache-2.0,
  BSD-2-Clause, BSD-3-Clause, ISC, MPL-2.0, the GPL and LGPL families, CC0-1.0, CC-BY-4.0,
  Unlicense).

It stores the result: `confirmed` with the licence, the notice text and the blob id of every
`.lean` file, or `refused` with a reason (`commit_not_found`, `commit_not_on_branch_or_tag`,
`licence_unrecognised`, `repository_too_large`). A fault (no network, a timeout, objects that do
not hash) is no result: the job is retried with backoff and the items stay `checking_source`.

Then, for each item, the worker reads the item's private candidate, takes each challenge file and
the solution file as the batch sealed them, and checks that their SHA-256 and length equal those
of the input with that path and role in the item's sealed attestation. It computes each file's git
blob id (`sha1("blob <n>\0" + bytes)`) and compares it with the blob id the walk gave that path.
Every file must match. Otherwise the item is `source_refused` with `file_missing` or
`file_differs` and the path.

What this trusts:

- SHA-1 as git uses it. A file crafted to collide with another under SHA-1 could make QED say the
  repository holds bytes it does not. The verified bytes are still the attestation's, by SHA-256.
- git and GitHub for one fact only: that the commit is on a branch or tag of the repository. The
  trusted side cannot recompute reachability without the whole history, so it reads git's answer.
  It decides whether to publish, never a verdict.
- The licence text recognised by phrases. The page shows the licence QED recognised and the
  notice text, and links the licence file at the commit.

### 4. Listing: a public run of the same bytes

A published item becomes a new public candidate under the repository's own project, found by the
repository's key and named as every repository source is (ADR 0004, `owner.repo`). Its source is
`published-batches`. Its external id is the repository key, the commit, the solution path and the
SHA-256 of the item's canonical pair inputs, so two clients that publish the same file at the same
commit share one candidate. Its spec is the item's spec with `origin` set to the
repository and commit. The worker queues a verify job for it, and `record.rs` lists the theorem as
it lists any pair: under the target's name, with its statement, axioms, kernel verdicts,
attestation, run date and reproduction commands. The attestation names the repository, the commit
and each file's path and SHA-256.

QED does not reuse the private verification. Making it public would mean an update of evidence and
a change to every read query. The public run costs one more run per item. In a library environment
every run must be redone anyway: ADR 0021 lists a run only when its own attestation names a library
replay, and the private runs name none. The daily sample, the environment sweeps and the rule that
a failed re-check takes a listing back apply to the public candidate as to any other.

Two proofs of one target in one repository share one theorem page, which shows the later
candidate's run. That is the existing rule for pairs.

### 5. Reported credit

Each reported contributor with provider `github` becomes, if it does not exist yet, an unclaimed
identity: kind `person`, handle `github:<login in lower case>`, display name the login as reported.
A credit row links the public candidate, that identity, the handle as reported, the client's
identity as the one who reported it, and the batch item. A contributor of another provider is
kept as text. Nothing about the credit enters the attestation or the verdict.

The theorem page and the API show "Reported credit": each contributor, a link to the GitHub
account or, once claimed, to the QED account, and who reported it. When a person signs in with
GitHub (when the account is made, when GitHub is linked to it, and at every later GitHub sign-in),
every unclaimed identity whose login matches theirs, ignoring case, is claimed by their account,
with GitHub's numeric ID recorded (`reported_identity_claims`). A claimed identity stays with that
account when the login later passes to someone else. A page of its own for an unclaimed
contributor (ADR 0013) is later work.

The credit grants nothing to the client. Its identity is only the reporter. It owns no project, no
candidate and no identity, and the public candidate has no owner.

### 6. Withdrawal

A source asks for a withdrawal through its observer or through the operator. QED does not infer it
from the repository: a commit date is what the repository writes, and Left to Solve's opt-out
covers files by their merge date. The client sends
`POST /api/v1/verification-batches/{id}/withdraw` with `{"items": [...], "reason": "..."}`. The
site records the request, and a `publish` job applies it: the theorem row is no longer public, the
public candidate is `skipped` so that no sweep runs it again, and the candidate's copy of the
source text is removed, so the API no longer serves the file. The item's publication is
`withdrawn`. No verdict, attestation or log entry changes: they hold the files' hashes and paths,
never their text. An observer that knows of an opt-out before it publishes leaves the item out.

## Consequences

- Publishing an item costs a source check per repository and commit, a comparison of hashes, and
  one public M run. For Left to Solve that is 66,000 runs once they can list.
- The Left to Solve items wait with `library_replay_required` until stubbi/qed#158. Their source
  check and comparison run now, so a wrong path or byte shows at once.
- New tables, all additive: `publication_sources`, `publication_source_files`,
  `publication_source_jobs`, `batch_publications`, `reported_credits`,
  `reported_identity_claims` and `publication_withdrawals`. The site inserts publication requests and withdrawals and enqueues
  jobs. The worker writes everything else.
- New worker metrics: `qed_publication_source_checks_total{result}` and
  `qed_publication_items_total{state}`. The site's requests are counted by route and status
  (`qed_http_requests_total`), as every route's are.
- `qed publish --batch <id> --repository <url> --commit <sha> [--item <key>]...` sends the request.
- `docs/verification.md` describes the step and what the trusted side reads from it.
