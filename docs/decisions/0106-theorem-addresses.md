# 0106: Theorem addresses follow renames, and earlier statements keep version addresses

Status: proposed, 3 Dec 2026 (issue 6).

## Context

A theorem's address is `/t/{project}/{name}`. Libraries rename lemmas: Mathlib keeps the old name as
a `@[deprecated]` alias for some months, deletes it, and sometimes uses the name again for another
statement. QED keyed a theorem by project and name only, so a deleted alias stayed listed at the
commit that last had it, and a name that came back with another statement replaced the page of the
old one without a notice. Papers, forum posts, DOIs and search engines link these addresses. ADR 0002
says that a changed statement is a new entry with a new DOI.

## Decision

- **The deprecation is data about the source.** `qed-export` reads each declaration's `deprecated`
  attribute (replacement and `since`) from the attribute's imported entries, in the export step,
  with no module code running. The trusted side bounds it (`qed_core::deprecation`) and stores it
  on the declaration. It is shown, returned and used to rank search results. It decides no verdict,
  no listing and no rename, and it is in no declaration hash; the digest of the describe file that
  carries it is sealed with the run and never compared by witnesses (docs/verification.md, "The
  trust boundary", "Witnesses"). Its replacement is the authors' word: pages, the API and MCP say
  which name they give, whether QED lists it in the same project (`replacement_url`) and whether it
  has the same type (`same_type`), and tell readers to check that record. They never call it the
  name to use.
- **A rename needs evidence of commit order.** QED never infers that one commit is newer than
  another from the time a candidate was made, from tag names or from dates. Before a project run,
  the worker names the commits of the project's listed public theorems (at most 64). The fetch step
  asks the clone which of them the run's commit descends from (`git merge-base --is-ancestor`) and
  writes the answer to a file in the step's work directory; the trusted side reads it, keeps only
  commits it asked about, and seals them in the step's outputs (`ancestry_checked`,
  `descends_from`). The answer is git's reading of the fetched commits, with parents read from the
  commits themselves (no commit-graph file, no replace refs) and every object hashed as it arrives
  (a local directory is cloned with `--no-local`), so it can only make a rename; it
  never changes a verdict. Descent is necessary for a rename and not sufficient for it to be the
  project's own history: QED verifies any commit a submission names, so a commit on a branch that
  descends from the listed commit and never merges renames as any descendant does, until a run
  that lists the old name again ends the redirect. The row stays in the list. Asking that the
  commit also be reachable from the default branch or a release tag is a follow-up.
- **The redirect follows the type along renames.** The old address redirects while renames carry
  the type the old name had to a listed theorem: the new name, or, when the new name was renamed
  again or reused for another statement, the name a later rename with that type leads to. Only
  rename rows count; a theorem with the same type under another name, without a rename, is not
  followed, since a type alone is no evidence that one theorem continues another. When no later
  rename carries the type to a listed theorem, the old address shows the record of its last
  statement at its version address, and its notice names the name it was renamed to. A redirect
  never leads to another statement's type. A statement's version record, and its DOI, follow the
  rename that statement went through even after its name is used again.
- **A rename is derived from recorded runs.** When a public passing run no longer declares a listed
  public theorem, the run's commit descends from the commit that theorem rests on, and exactly one
  theorem of that run has the same `type_sha256`, the worker records a rename in the transaction
  that records the run, and the old theorem's status becomes `renamed`. With no successor or with
  two there is no rename. The rule reads only public runs and only theorems that rest on a public
  run.
- **A rename goes when its run goes.** A failed re-check of the same subject in the same
  environment takes the run back (docs/verification.md, "Listing"); the theorems it renamed go back
  to the run of their own last declaration, with the listing rule's judgement of it, or `failed`
  when a failed run took that run back too. The rename row
  stays, and the list marks it `taken_back`. Every row is recomputable: replaying the recorded runs
  in log order through `db::record` writes the same rows and statuses.
- **A renamed address answers 301** to the new name, on pages, `.md` and the REST API, with
  `Cache-Control: public, max-age=3600`. A badge for the old name shows the new name's status. A
  later run that lists the old name again ends the redirect, so a client must not keep it for ever.
  MCP has no redirect; `get_theorem` answers with the new record and `redirected_from`.
- **An earlier statement keeps a version address**, `/t/{project}/{name}?statement={statement_sha256}`,
  in the manner of an old revision's `oldid`. It shows the newest passing public run of the
  theorem's own project in which the listing rule listed the name with that statement (verified or
  conditional, stored per declaration as `declarations.listing`), not taken back by a later failed
  run of the same subject in the same environment. The page and record show that status and that
  run's date. It is `noindex, follow` with its own canonical address; the current statement's
  version address answers 302 to the theorem's address.
- **DOIs resolve by the same rule** (`read::versions::record_run` serves both): the theorem's address
  while it states the DOI's statement, the new name after a rename while that name states it, else
  the version address.
- **Sitemaps hold current addresses only.** A renamed theorem is not listed; version addresses are
  never in a sitemap.
- **Mirrors read in log order.** `GET /api/v1/renames` and `/data/renames.jsonl` page by the run's
  log position, which follows commit order of the recording transactions, so a cursor never skips a
  row that commits later.

## Alternatives

- **Order commits by candidate time, tag names or commit dates.** A submission of an old commit, or
  an adapter that stores tags in name order, makes an older commit look newer; a commit date is the
  author's claim. Each would let an old commit rename current names back to old ones, with a
  permanent row in the published list. Ancestry from the repository is the one order QED can show.
- **Let the deprecation choose among successors.** The attribute is the author's word and is not
  sealed. Letting it pick a successor would make it decide a listing. With two successors of the
  same type there is no rename, and the page shows the deprecation.
- **Rename by `statement_sha256`.** Stricter: a definition the statement uses that changed in the
  same release would hide the rename. The issue asks for the type hash, and a renamed lemma keeps
  its type. When the new name's statement hash differs, the old DOI goes to the version address,
  so no DOI leads to a statement it does not name.
- **A redirect by deprecation alone.** A replacement with another type is shown and linked, never
  followed by a redirect.
- **Version status from the axioms alone.** A declaration the listing rule judged `unchecked` would
  read as verified. The judgement is stored when the run is recorded.
- **A path suffix for versions** (`/t/{project}/{name}/v/{hash}`). A Lean name may hold `/` in a
  `«»` part, and the address takes the name as one decoded segment, so a suffix is ambiguous. A
  query parameter is not.
- **Version numbers** (`…/v/2`). Runs can be recorded out of commit order, and a re-check of an older
  commit can come later, so numbers would depend on the order of recording. The statement hash is
  the statement's identity.
- **A `renamed` flag beside the status.** Every list, search, feed, count and sitemap reads the
  listed statuses through partial indexes. A status that is not listed leaves all of them without
  touching their queries.
- **Keeping a deleted theorem with no successor out of the listing.** It was verified at its commit,
  and its address has nowhere else to go. It stays listed at that commit; a follow-up may mark
  theorems that are not in the project's latest verified commit.

## Consequences

- `migrations/3060_theorem_renames.sql`: deprecation columns and `listing` on `declarations`, the
  `renamed` status, the `theorem_renames` table with each row's log position.
- The fetch step of a project run takes the commits to compare and records which of them the commit
  descends from. A run without that evidence renames nothing.
- The listing half of the same order problem predates this change: a run of an older commit whose
  candidate is newer still moves a theorem back to that commit's statement (COR2-02). It needs the
  same evidence and is its own issue.
- `GET /api/v1/renames`, the MCP tool `list_renames` and `/data/renames.jsonl` publish every rename
  for mirrors; issue 10's dated snapshots read them.
- A version page and the current page link each other; the current page lists former names and
  earlier statements, read through `web_declarations_name` and `theorem_renames_to`.
- Renames before this change are not derived: runs recorded earlier have no deprecation and no
  rename rows. QED has recorded no production run yet.
