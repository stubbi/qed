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
  on the declaration. It is shown, returned and used to rank search results; it is never part of a
  verdict, a hash, an attestation or the listing rule (docs/verification.md, "The trust boundary").
- **A rename is derived from recorded runs.** When a public passing run of a newer commit no longer
  declares a listed theorem, and a theorem of that run has the same `type_sha256`, the worker
  records a rename in the transaction that records the run, and the old theorem's status becomes
  `renamed`. The successor is the name the old declaration's deprecation points to, else the only
  one with that type that is not deprecated, else the only one. With two candidates and nothing to
  choose between them there is no rename.
- **A renamed address answers 301** to the new name, on pages, `.md`, badges and the REST API, with
  `Cache-Control: public, max-age=3600`. A later commit that declares the old name again lists it
  again, so a client must not keep the redirect for ever. MCP has no redirect; `get_theorem` answers
  with the new record and `redirected_from`.
- **An earlier statement keeps a version address**, `/t/{project}/{name}?statement={statement_sha256}`,
  in the manner of an old revision's `oldid`. It shows the newest passing public run of the
  theorem's own project that listed the name with that statement, without `sorry` and not taken
  back by a later failed run of the same subject in the same environment. It is `noindex, follow`
  with its own canonical address; the current statement's version address answers 302 to the
  theorem's address.
- **DOIs resolve by the same rule** (`read::versions::record_run` serves both): the theorem's address
  while it states the DOI's statement, the new name after a rename while that name states it, else
  the version address.
- **Sitemaps hold current addresses only.** A renamed theorem is not listed; version addresses are
  never in a sitemap.

## Alternatives

- **Rename by `statement_sha256`.** Stricter: a definition the statement uses that changed in the
  same release would hide the rename. The issue asks for the type hash, and a renamed lemma keeps
  its type. When the new name's statement hash differs, the old DOI goes to the version address,
  so no DOI leads to a statement it does not name.
- **A redirect by deprecation alone.** The attribute is the source's word; a replacement with
  another type is shown and linked, never followed by a redirect.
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

- `migrations/3060_theorem_renames.sql`: deprecation columns on `declarations`, the `renamed` status,
  the `theorem_renames` table.
- `GET /api/v1/renames`, the MCP tool `list_renames` and `/data/renames.jsonl` publish every rename
  for mirrors; issue 10's dated snapshots read them.
- A version page and the current page link each other; the current page lists former names and
  earlier statements, read through `web_declarations_name` and `theorem_renames_to`.
- Renames before this change are not derived: runs recorded earlier have no deprecation and no
  rename rows. QED has recorded no production run yet.
