# 0045: Publish verified batch items

Status: proposed, 13 Dec 2026. The owner decided its open questions on 13 Dec 2026 (section 8:
publish the private verification, publish Left to Solve's earlier files, keep every recognised
licence). Builds on ADR 0017 (verification requests from independent clients), whose "separate
explicit publication operation" this is and which it amends, ADR 0013 (accounts and attribution),
ADR 0021 (library environments) and ADR 0004 and 0009 (project names). It follows the owner's
decision of 13 Dec 2026 that outside sources reach QED only through the batch API (ADR 0043,
stubbi/qed#256).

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
  the site and the API select `visibility = 'public'`. A private verification cannot become public
  by an update.
- `crates/qed-core/src/db/record.rs` is the only code that writes a verdict and the listing a
  passing run makes.
- The worker pod has no Internet egress. Only a fetch step's pod reaches the git hosts. The worker
  runs with 1,536 MiB of memory.
- A pass in `v4.33.1-fc-9097e2f9`, whose counted kernels replay only the run's own modules, lists
  nothing unless the run's own attestation names a sealed replay of the library that the database
  holds (ADR 0021, decision 3; the replay is stubbi/qed#270).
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
- An item has at most one publication in progress or done. One refused at a source
  (`source_refused`) may be requested again from another source; the database holds that with a
  unique index on the item over every publication that is not `source_refused`. A repeat of the
  same request changes nothing and answers `200`. A request that records at least one item
  answers `202`.
- The answer is the batch status that `GET /api/v1/verification-batches/{id}` returns. Each item
  carries `publication`, null until it is requested, and otherwise the one in progress or done, or
  else the latest refused one.

| Status | Code | When | Next step in the message |
| --- | --- | --- | --- |
| `400` | `bad_request` | The body is malformed, names an unknown key twice or names a key the batch lacks | Fix the field the message names |
| `401` | `verification_authentication_required` | No current `qedv_` credential | Use the batch's credential |
| `404` | `not_found` | The batch is another client's or does not exist | Use a batch this client submitted |
| `409` | `publication_not_eligible` | A named item, or with `items` omitted every item, has not finished, did not pass, did not match its requested claim, or is no pair | The message names the first such item and why |
| `409` | `publication_source_conflict` | An item's publication from another repository or commit is in progress or done | Publish it from the source it was requested from |
| `429` | `verification_busy` or `rate_limited` | Too many admissions at once | Retry after `Retry-After` |

`publication` holds `state`, `reason` (a code), `message` (a sentence with the next step),
`repository`, `commit`, `requested_at`, `licence`, and, once QED published it, `theorem` (the
theorem's path, while it is listed) and `verification_id` (the public verification).

| `state` | Meaning |
| --- | --- |
| `checking_source` | QED has not compared the item with the repository yet |
| `source_unavailable` | QED could not read the repository at that commit after its retries. Publishing again queues another check |
| `source_refused` | The repository does not exist, is not public or has moved, the commit is not in it or on no branch or tag, its licence or notice cannot be read, it is larger than QED reads, or a file of the item is missing there or has other bytes. `reason` says which. Publish it from another source |
| `waiting` | `library_replay_required`: the item's run took the library's compiled modules as given and names no replay of them (section 2) |
| `not_listable` | The item's pass lists nothing under the listing rules, or its files were withdrawn when another client published them (`withdrawn`) |
| `published` | QED published the item's verification and lists the theorem |
| `not_listed` | QED published the verification, and a later run of the same files took the listing back; `reason` is the theorem's status |
| `withdrawing`, `withdrawn` | The source asked for the item to be withdrawn (section 6) |

### 2. Eligibility

The site checks the cheap conditions when the request arrives, with the query that already gives
an item's verdict and claim match: the item is a pair, its job finished, its latest finished
verification is a QED `pass`, and `matches_requested_claim` is true.

The worker then reads the item's sealed private attestation again, checks its seal, and judges
listing with the rule that already decides it: `listing::judge` over `listing::counted_kernels`
and the claim's axioms. A pair lists only as `verified`. Any other judgement makes the item
`not_listable`, with the judgement as its reason.

ADR 0021 still applies. Only a private run whose own attestation names a sealed replay of its
library, which the database still holds, can list (stubbi/qed#270 adds the replay, and its check
in `record.rs` applies to a publication as to any run). A run that took the library as given and
names no replay is `waiting` with `library_replay_required`, and its message says what to do:
once QED has replayed the library, the observer submits the item again in a new batch (a fresh
private run, which names the replay) and publishes the new item. QED never runs it again publicly
on its own. When QED first seals a replay of an environment's library
(`db::library_replay::seal`), `db::batch_publications::requeue_waiting` re-reads the environment's
waiting publications in the same transaction; sealing the same set again reads nothing.

A run that reused a compiled module another private run built names that run in its attestation
(ADR 0023), and a public record never names a private run. Such an item is `not_listable` with
`private_module_reused`, unless another item already published the same files at the same source:
then it shares that publication and adds its credit, and nothing of its own run is recorded. A run
of the item that compiles its modules itself, or reuses only public
records, can be published. Batch runs keep reusing their client's private records, so that a batch
stays fast; publication is decided later, item by item.

### 3. The source check

A `publish` job runs once per repository and commit (`publication_sources`) and its result serves
every item that names them. One job checks a source at a time (`check_job`); another job of the
same source waits a minute without using an attempt. The check runs one step,
`fetch:publication-source`, through the executor that runs every other step. In Kubernetes that
is a pod labelled as a fetch step, the only pods with egress to git hosts; a step the cluster has
no room for waits for room without using an attempt, as a run does. The step runs QED's own script
with the verifier image's git: hooks off, redirects not followed, HTTPS only
(`GIT_ALLOW_PROTOCOL`), no submodules, no checkout, nothing from the repository executed. Every
git command that fails ends the step with its exit code. It writes:

1. the raw commit object, and every tree object of the commit (`git fetch --filter=blob:none
   --depth=1` into a bare repository, then `git cat-file --batch` of the root tree and of
   `git ls-tree -r -d`);
2. the bytes of each root licence file (`LICENSE`, `LICENSE.md`, `LICENSE.txt`, `LICENCE`,
   `COPYING`) and notice file (`NOTICE`, `NOTICE.md`, `NOTICE.txt`) that the commit has as a
   regular file, fetched by blob id;
3. whether the commit is in the history of the repository's branches and tags alone
   (`refs/heads/*` and `refs/tags/*`, fetched with `--filter=tree:0` into a second bare
   repository, so a `master` branch is fetched too). The step lists that history (`git rev-list
   --all`) and looks for the commit in the list. It never names the commit to git there: in a
   partial clone git fetches an object it lacks by its hash, and on 13 Dec 2026 that fetched a
   pull request's head through the repository's URL, which would have counted it as the
   repository's.

The worker reads these files with bounded sizes and checks them without git:

- the commit object hashes to the commit asked for (`sha1("commit <n>\0" + bytes)`), and its first
  header names the root tree;
- every tree object hashes to its name, and every tree that a reachable tree names is present.
  The trees stream from the step's file, and walking from the root keeps the path and blob id of
  each `.lean` file and of the root's licence and notice files, counting the rest. A link, a
  submodule, a duplicate or an unsafe name is recorded as such and never read as a file. The walk
  reads at most 64 MiB of tree objects, 2,000,000 entries, 4,096 bytes per path and 1,000,000
  kept paths of 64 MiB together, and drops each tree's bytes once the last directory holding it
  was read; at those bounds it peaked at 218 MiB;
- the first licence file at the root is a regular file of at most 1 MiB that hashes to the blob id
  of its path, and all of its text is one licence QED recognises (`qed_core::licence::recognise`):
  it matches that licence's SPDX template (the SPDX License List's, with its variable and optional
  parts, each variable part standing for at most 200 characters) once letter case, quotes, dashes,
  brackets, white space, rules, boxes of `*`, a URL's trailing `/` and the Free Software
  Foundation's addresses are made uniform, with nothing left over but copyright lines and a
  title. The Apache License may end with its boilerplate notice filled in and the appendix's
  instructions left out, as the appendix asks. A text that holds a licence and more, such as another licence or a clause that takes
  a right away (the JSON licence, the Commons Clause), is no licence QED recognises. An
  `SPDX-License-Identifier` line counts when it names exactly one recognised licence and the rest
  of the file is that licence's text or only copyright lines;
- a notice file at the root, if there is one, is a regular file of at most 64 KiB of UTF-8 without
  NUL that hashes to its blob id. QED shows it with every item it publishes from the repository
  (the Apache License 2.0, section 4(d)), so a notice it cannot show refuses the source.

It stores the result: `confirmed` with the licence, the notice and the blob id of every `.lean`
file, or `refused` with a reason (`repository_not_found`, `repository_moved`, `commit_not_found`,
`commit_not_on_branch_or_tag`, `licence_unrecognised`, `notice_unreadable`,
`repository_too_large`). A refusal reaches every item that waits for the source in the same
transaction. A refusal about what GitHub showed (`repository_not_found`, `repository_moved`,
`commit_not_found`, `commit_not_on_branch_or_tag`) may change: an item requested later from such a
source, or requested again after such a refusal, waits for a new check, which the next `publish`
job begins. The site records a request again only by its time (`requested_at`), and the worker
takes the item up again unless it was requested from another source meanwhile: it is in progress
or done there, or its request there is later. A refusal about the commit's own files is final: an
item requested later from that source is refused at once, and an item refused there before for
what GitHub showed takes the final refusal, so asking for it again records nothing. A fault (no
network, a timeout, a root file the trees name that the step did not write, objects that do not
hash) is no result: the job is retried with backoff and the items stay `checking_source`.

Then, for each item, the worker reads the item's private candidate, takes each challenge file and
the solution file as the batch sealed them, and checks that they are exactly the inputs of the
item's sealed attestation, each with the SHA-256 and length of the input with that path and role.
It computes each file's git blob id (`sha1("blob <n>\0" + bytes)`) and compares it with the blob id
the walk gave that path. Every file must match. Otherwise the item is `source_refused` with
`file_missing`, `file_differs` or `inputs_differ` and the path.

What this trusts:

- SHA-1 as git uses it. A file crafted to collide with another under SHA-1 could make QED say the
  repository holds bytes it does not. The verified bytes are still the attestation's, by SHA-256.
- git and GitHub for one fact only: that the commit is on a branch or tag of the repository. The
  trusted side cannot recompute reachability without the whole history, so it reads git's answer.
  It decides whether to publish, never a verdict.
- The licence text recognised as above. The page shows the licence QED recognised and the notice
  text, and links the licence file at the commit.

### 4. Publishing the private verification

QED publishes the item's own private verification, by adding rows and never by updating evidence
(the owner's decision A). In one transaction, the worker:

- finds or makes the public candidate under the repository's own project, found by the
  repository's key and named as every repository source is (ADR 0004, `owner.repo`). Its source is
  `published-batches`, it has no owner and no job, and its external id is the repository key, the
  commit, the solution path and the SHA-256 of the item's canonical pair inputs and environment, so
  two clients that publish the same files in the same environment at the same commit share one
  candidate. Its spec is the item's spec with `origin` set to the repository and commit;
- records, through `record.rs` with the intent `Publication`, a public verification that carries
  the private verification's sealed attestation and its SHA-256, linked to that candidate, with the
  private run's declarations, and lists the theorem as any pair: under the target's name, with its
  statement, axioms, kernel verdicts, attestation, run date and reproduction commands. Its steps,
  and their logs, are the private run's;
- seals a publication record in the log. Its log entry seals the SHA-256 of a
  `qed.publication/v1` record (`publication_records`): the attestation's SHA-256, the repository
  and commit, each file's path, role, git blob id and SHA-256, the licence's path, blob id and
  identifier, the notice's path and blob id, and when QED read the source. So the binding of the
  verified bytes to the repository and commit is in the signed log. The private run's earlier
  entry seals the attestation itself.

The private verification, its run, its declarations and its log entry stay as they are, and the
86 queries that filter on public visibility stay as they are. Nothing runs again. One schema change
makes this possible: an attestation is unique per visibility instead of overall, and a private
verification is published at most once (`publication_records.private_verification_id` is
unique). `verify-log`, the backup manifest and the API read a publication's entry: the
verification's JSON shows the record as `publication`, and a log entry says whether it seals an
attestation or a publication.

The attestation's subject still names the batch's source, `verification-requests`, and the item's
private external id, and its run is the private run. That is accepted: the subject is what QED ran,
and the publication record says where QED found the same files. The `spec.json` QED serves for the
public verification takes the source, external id and origin its attestation names, so a witness
that runs it reproduces the attested subject and is compared with QED's run.

A publication that would list nothing is recorded in a savepoint and taken back whole, and the item
says why (`not_listable`, or `waiting` for a library run). A candidate already published is not
published again: a later item with the same files at the same source shares its public
verification and adds its reported credit. The daily sample, the environment sweeps and the rule
that a failed re-check takes a listing back apply to the public candidate as to any other. A
re-check runs the candidate's own spec, whose subject differs from the attested one, so the
take-back matches a listing that rests on the candidate's publication by the candidate and the
environment. Two
proofs of one target in one repository share one theorem page, which shows the later candidate's
run; that is the existing rule for pairs.

### 5. Reported credit

Each reported contributor with provider `github` becomes, if it does not exist yet, an unclaimed
identity: kind `person`, handle `github:<login in lower case>`, display name the login as reported.
A credit row links the public candidate, that identity, the handle as reported, the client's
identity as the one who reported it, and the batch item. A contributor of another provider is
kept as text. Nothing about the credit enters the attestation or the verdict.

The theorem page and the API show "Reported credit": each contributor once, a link to the GitHub
account or, once claimed, to the QED account, and every client that reported it. When a person
signs in with GitHub (when the account is made, when GitHub is linked to it, and at every later
GitHub sign-in), every unclaimed identity whose login matches theirs, ignoring case, is claimed by
their account, with GitHub's numeric ID recorded (`reported_identity_claims`). A claimed identity
stays with that account when the login later passes to someone else. A page of its own for an
unclaimed contributor (ADR 0013) is later work.

QED does not resolve a reported login to GitHub's numeric ID when it publishes: the worker has no
egress to `api.github.com`, and the fetch step's pod reaches GitHub for git only. A login that
changed hands between the report and the first sign-in is claimed by whoever holds it then. That is
the risk the claim's numeric ID records, and it is later work to close.

The credit grants nothing to the client. Its identity is only the reporter. It owns no project, no
candidate and no identity, and the public candidate has no owner.

### 6. Withdrawal

A source asks for a withdrawal through its observer or through the operator. QED does not infer it
from the repository: a commit date is what the repository writes, and Left to Solve's opt-out
covers files by their merge date. The client sends
`POST /api/v1/verification-batches/{id}/withdraw` with `{"items": [...], "reason": "..."}`. The
site records the request, and a `publish` job applies it. Once every client that published the
same files withdrew them, the theorem row is no longer public, the public candidate is `skipped`
so that no sweep runs it again and no later item publishes it again, and the candidate's copy of
the source text is removed, so the API no longer serves the file. The worker locks the candidate
first, as recording a run of it does. The item's publication is `withdrawn`. No verdict,
attestation or log entry changes: they hold the files' hashes and paths, never their text. A
withdrawal waits for a settle that is publishing the item, so it applies to what the settle
published. A withdrawn theorem stays off the site: a later publication of any proof of the same
target from the same repository is `not_listable` with `withdrawn`. An observer that knows of an
opt-out before it publishes leaves the item out.

### 7. Licences

Publication accepts every licence `licence::recognise` names: MIT, Apache-2.0, BSD-2-Clause,
BSD-3-Clause, ISC, MPL-2.0, GPL-2.0, GPL-3.0, LGPL-2.1, LGPL-3.0, AGPL-3.0, CC0-1.0, CC-BY-4.0 and
the Unlicense (the owner's decision C).

### 8. The owner's decisions of 13 Dec 2026

- **A.** Publish the private verification itself, never a public re-run, by adding rows as section
  4 describes. Only a private run whose own attestation names a sealed library replay set can list
  (ADR 0021, stubbi/qed#270); publication of an earlier run answers `library_replay_required`, and
  the observer submits those items again. Waiting publications are read again when a replay set
  is first sealed. ADR 0017 is amended to match.
- **B.** Left to Solve's files merged before 29 Nov 2026, which its NOTICE says the author may ask
  to have removed, are published. A removal request is a withdrawal through the existing endpoint.
- **C.** Every licence QED recognises is accepted (section 7).

## Consequences

- Publishing an item costs a source check per repository and commit and a comparison of hashes.
  QED runs nothing again to publish.
- The Left to Solve items verified before a library replay is sealed name none, and wait with
  `library_replay_required`. Each costs one more private run when the observer submits it again
  after the replay. Their source check and comparison run now, so a wrong path or byte shows at
  once.
- A published theorem's attestation names `verification-requests` and a private external id; the
  publication record beside it names the repository, the commit and the files.
- An item whose run reused a private module record waits for a run of it that did not, which only a
  public record of the module or a run without reuse gives. For a client whose items share
  statement modules, that can be most of them.
- A licence file that holds more than a recognised licence, or a short licence notice in place of
  the licence's text, refuses the source.
- New tables: `publication_sources`, `publication_source_files`, `publication_source_jobs`,
  `batch_publications`, `publication_records` (evidence: the worker appends, nobody updates),
  `reported_credits`, `reported_identity_claims` and `publication_withdrawals`. One change to an
  existing table: `verifications.attestation_sha256` is unique per visibility. The site inserts
  publication requests and withdrawals, by the columns a request names, and enqueues jobs; it can
  neither confirm a source nor mark an item published. The worker writes everything else.
- New worker metrics: `qed_publication_source_checks_total{result}` and
  `qed_publication_items_total{state}`. The site's requests are counted by route and status
  (`qed_http_requests_total`), as every route's are.
- `qed publish --batch <id> --repository <url> --commit <sha> [--item <key>]...` sends the request.
- `docs/verification.md` describes the step, what the trusted side reads from it, and the log
  entry of a publication.
