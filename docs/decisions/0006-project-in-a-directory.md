# 0006: A Lake project in a directory of its repository is a project of its own

Status: proposed, 3 Dec 2026.

## Context

Many repositories keep their Lake project in a directory: `lean/` in a repository that also holds
papers, or one directory per project in a monorepo. A project candidate named a repository and a
commit only, and the run built at the checkout's root, so none of these could be checked.

A build is unique per project, commit and toolchain (`builds`), and a theorem page is
`/t/{project}/{Lean.Name}`. Two directories of one repository at one commit would share a build
and could declare the same name (`Challenge.main` in each), so they cannot share a project.
ADR 0004 says a repository has one project.

## Decision

1. A project candidate may name a directory inside its repository (`ProjectSpec.path`). The run
   fetches the whole repository, then builds, fetches packages and exports in that directory. The
   directory must be relative, of ASCII letters, digits, `.`, `_` and `-` in parts separated by
   `/`, with no empty, `.` or `..` part and no part that starts with a dot
   (`qed_core::project::project_directory`). After the fetch, every part must be a real directory
   of the checkout: a link is refused, never followed. The whole checkout is still scanned for
   compiled files.
2. The directory is part of the candidate's identity (`{repo}@{commit}:{path}`), of the
   attestation's subject (`subject.path`, left out for a project at the root so that existing
   digests stay as they are), and of the project's: the key is the repository's key, `//` and the
   path, and the name is `owner/repo/path`.
3. The slug takes ADR 0004's hashed form (`github-owner-repo-path-` and 12 hex digits), because
   `owner.repo.path` could be the GitHub repository `owner/repo.path`.
4. Submissions through the site, the API (`path`) and MCP (`path`) take the directory. The site
   reads `lean-toolchain` from it.

## Consequences

- Anthropic's `formal-math` projects, `openai/math`'s `lean/`, FlashProve's `lean/` and 328
  registry entries in subdirectories can be checked (docs/sources.md).
- The theorem page's commands change into the directory before they build, and source links and
  the API's `file` name the file from the repository's root.
- A project at the root keeps its key, slug, candidates and attestation digests.
- A package the project requires by a path outside its directory (`require x from "../x"`) is not
  in the build's mounts; such a build fails or faults with Lake's message.
- ADR 0004 still holds for each directory: one project per repository and directory.
