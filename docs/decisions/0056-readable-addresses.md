# ADR 0056: Readable addresses

Status: accepted (19 Dec 2026). Amends ADR 0004, which named a project by host, owner and
repository, and ADR 0051, which put profiles at the root.

## Context

Theorems lived at `/t/{project}/{name}`, runs at `/v/{id}`, releases at `/r/{id}`, and a profile's
tabs at `/{owner}/{tab}`. The project key in a theorem address is an internal slug. A person who
reads `qedsquare.com/t/mathlib/Nat.add_comm` learns less than one who reads
`qedsquare.com/leanprover-community/mathlib4/Nat.add_comm`, and the second one is the address of
the source on GitHub with a declaration name added.

## Decision

Addresses follow the repository.

| Thing | Address |
| --- | --- |
| Profile | `/{owner}` (ADR 0051), tabs at `/{owner}?tab=projects` |
| Project | `/{owner}/{repo}` |
| Lake project in a directory (ADR 0009) | `/{owner}/{repo}/{dir…}` |
| Theorem | `/{owner}/{repo}[/{dir…}]/{Decl}` |
| Project run list | `/{owner}/{repo}[/{dir…}]/-/runs` |
| Run | `/runs/{8 hex}` |
| Theorem tabs | `?tab=runs`, `?tab=uses`, `?tab=used-by`, `?tab=discussion` |
| Open Graph image | `/og{page}.png`, for a page at `{page}` |
| Badge | `/badge{page}.svg` |
| Fallback for a record with no repository | `/p/{slug}/{Decl}` |
| Fallback for another host | `/src/{host}/{path…}/{Decl}` |

### One address per project

A project's address is stored in `projects.address` and set by a database trigger. The trigger is
the only place the rule exists. Code reads the column and never rebuilds the address. A project
with a `repo_key` gets `{owner}/{repo}` from it. A registered project without one that has a
GitHub `repo_url` gets the same shape from the URL. A native project of a handle gets
`{handle}/{project}`. A project on another host gets `src/{host}/{path}`. Any other project gets
`p/{slug}`.

The migration fills the column for existing rows. It ranks rows with a `repo_key` first, then
registered projects, then owned projects, and orders each group by `created_at` and then by `id`.

After the backfill, the first writer of an address wins. A later project that would take the same
address gets `p/{slug}` instead. Concurrent inserts take an advisory lock inside the trigger, so
neither fails.

This differs from ADR 0013, where the GitHub owner wins when a GitHub owner and a handle hold the
same name. The case is rare. A handle that equals a GitHub login belongs to that account, so a
second claimant of the name seldom exists. When it does, the project that arrives later is at
`p/{slug}` and keeps working.

Renaming a handle does not recompute addresses. A published address stays what it was. The old
name still resolves to the project, and the page's canonical URL is the stored address.

A change to a project's `repo_key`, `repo_url`, slug or owner recomputes its address, and the old
address then answers 404 with no redirect, because QED keeps no record of former addresses.

### Resolution

- A path resolves to the longest project address that is a prefix of it. The rest is the
  declaration name.
- A directory project wins over a theorem of the same name. Such a theorem is reachable through
  its `p/{slug}` address and the API.
- A profile's own files win over a repository of the same name: `/{owner}/avatar/{file}`,
  `/{owner}/feed.xml`, `/{owner}/cite.bib` and `/{owner}/cite.json` are served before a project
  address is resolved. A repository named `feed.xml`, `cite.bib` or `cite.json` has no page at
  its address, and a theorem of a repository named `avatar` has none at `/{owner}/avatar/{Decl}`.
- Case folding applies to the owner and repository segments only. A request in upper case
  answers 308 to lower case. A declaration name keeps its case.
- `-` is not a Lean identifier. A project whose path has a `-` segment gets `p/{slug}`, so that
  `/-/runs` cannot be confused with a name.
- `p` and `src` join the reserved names of ADR 0051, with `runs`.
- A reserved owner is written `/@name`, as in ADR 0051, and so are its projects:
  `/@name/{repo}/{Decl}`.

### Runs

A run lives at `/runs/{8 hex}`, the first 8 hexadecimal characters of its id. The full id also
works. A prefix that matches more than one run answers 300 with the candidates. A run's canonical
address is its shortest unique prefix of at least 8 characters.

### Old addresses

`/t/…`, `/v/{id}`, `/r/{id}` and `/{owner}/{tab}` answer 308 to the new address. Search engines
follow it, and external links keep working. API v1 keeps `/api/v1/theorems/{project}/{*name}` and
adds `/api/v1/theorems/by-path/{*path}`. Theorem responses carry `path` and `url`. MCP tools that
take a project and a name also take `path`.

## Consequences

- A theorem's address names its repository, so a reader can tell where it came from.
- The rule has one source, the trigger. A test compares it with the Rust function that
  previews an address.
- Sitemaps, canonical URLs, JSON-LD, feeds, Open Graph images and IndexNow use the new addresses.
- DOIs resolve through `/doi/{doi}` to the theorem address (ADR 0002).
- A name that is both a directory project and a theorem has one reachable page at the shared
  address.
