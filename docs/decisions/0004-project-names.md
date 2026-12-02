# 0004: A project is its repository, named by host, owner and repository

Status: proposed, 2 Dec 2026.

## Context

The worker named a repository's project after the last segment of its URL and wrote it with
`insert … on conflict (slug) do update set name, repo_url`. A submission of
`https://github.com/anyone/mathlib` therefore listed its theorems under `/p/mathlib` and replaced
Mathlib's repository URL on that page. The site named submissions `{owner}-{repo}`, which joins with
a character owners may contain: `leanprover/community-mathlib4` and
`leanprover-community/mathlib4` both give `leanprover-community-mathlib4`, so whoever submits first
holds the name the other would expect. Its fallback for a taken name updated the row that held the
longer name too.

How three registries of code and models name what they host:

- **GitHub**: `owner/repository`. An owner is a user or an organisation and is unique on the host;
  a repository is unique within its owner. Both ignore case. Owners use letters, digits and single
  hyphens; repositories also use `.` and `_`. Nobody can create a name in another owner's
  namespace.
- **Hugging Face**: models, datasets and spaces are `owner/name` under a user or an organisation,
  the same scheme.
- **Reservoir**, Lean's package index: Lake looks packages up by owner and package name
  (`/packages/{owner}/{name}`, `Lake.Reservoir.pkgApiUrl`); the index QED reads is laid out as
  `<owner>/<name>/`, with alias files for renamed packages. Its owners are GitHub owners.

All three scope a name by its owner, so a name can only be taken inside one's own namespace.

## Decision

1. A project's identity is its repository: the host, the owner and the repository path, in lower
   case on hosts that ignore case, without a trailing `/` or `.git`
   (`qed_core::project::RepoId::key`, column `projects.repo_key`, unique). A repository has one
   project. A candidate finds its project by that key, never by a name.
2. Names follow the owner-scoped pattern of the three registries above, in one path segment:
   `owner.repository` for GitHub. GitHub owners cannot contain a dot, so this names exactly one
   repository. Other hosts, other path shapes and local paths get the host label, the path and the
   first 12 hex digits of the key's SHA-256 (`gitlab-group-sub-repo-1a2b3c4d5e6f`).
3. Names the operator registers for a source (`mathlib`, a catalogue) use `[a-z0-9-]` and never
   end in `-` and 12 hex digits, so no repository derives one. A registered name that another
   repository holds is an error for the operator, never a silent rename.
4. Nothing rewrites an existing project's name, slug or repository URL on behalf of another
   repository. A new repository whose name is taken (only possible against a project without a
   key) takes the name with 12 more hex digits; if that is taken too, ingest stops with an error.
5. A project keeps its slug. `/p/{slug}`, `/t/{slug}/{name}` and every slug assigned before keep
   working. A repository that a registered project already has (Mathlib's own repository,
   submitted at a commit) lands in that project, under its registered name.

## Consequences

- `https://github.com/anyone/mathlib` is `/p/anyone.mathlib`, named `anyone/mathlib`; `/p/mathlib`
  is unchanged. Tests: `crates/qed-worker/tests/project_names.rs`,
  `crates/qed-web/tests/project_names.rs`, the unit tests in `crates/qed-core/src/project.rs` and
  `crates/qed-core/src/db/registry.rs`.
- The release tags of a library, its Reservoir entries and submissions of its repository share one
  project, whichever comes first.
- Migration `0004_engine_project_identity.sql` keys projects made before it from their GitHub URLs,
  the older of two projects of one repository keeping the key. Projects from other hosts made
  before it stay without a key; a submission of their repository makes a new project.
- A repository that moves to another owner or host is a new project. Following renames, as GitHub's
  redirects and Reservoir's aliases do, is open.
