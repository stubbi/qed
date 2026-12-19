# Registry UX: clean addresses, theorem page, one search, runs

Date: 18 Dec 2026. Status: approved in mockups by the owner.

## Intent

A first-time visitor arriving at a theorem from a search must understand the page in one read,
trust it because the evidence is right there, and come back. The interface should feel like a
well-made repository page on GitHub. Today it reads like machine output instead: labels that explain
themselves ("author's docstring"), timestamps nobody needs ("counted 2026-12-18 18:18 UTC"), two
different search boxes, a strip of squares that looks like a broken chart, raw run logs, and links
that send people to GitHub.

The owner's notes, and the patterns abstracted from them:

| Note | Pattern applied everywhere |
| --- | --- |
| Home search differs from explore search | One component per action |
| "author's docstring" label | Provenance on hover, never as visible copy |
| "checked again 15 Dec 2026", "counted … UTC" | One plain date; the exact time on hover; drop dates with no use to the reader |
| The kernel strip in lists | Lists show one status mark; detail lives on the detail page |
| "Copy name" on every card | One Copy menu on the theorem page, with what people and agents actually copy |
| Links out to GitHub | Every name links to a QED page; one explicit "Source on GitHub" link per record |
| `/t/github-…-ad988e62e4a4/…` | Addresses people can read and guess |
| No DOI | Turn DOIs on; cite the DOI |
| Metadata as a list of facts | A sidebar widget, like GitHub's About box |
| Runs hard to read | Grouped steps in plain words; raw output on demand |
| "Check it yourself" Markdown block | A Reproduce menu with one copyable line per method; the badge as a preview with Copy |

The approved mockups are `theorem-v1.html`, `search-v1.html` and `run-v1.html`, in
`docs/superpowers/specs/2026-12-18-registry-ux-mockups/` (they load fonts from `/files/`, so open them
for layout, not type). They show layout and behaviour. Placeholder data in them
(the DOI value, the field tags, `qed reproduce`, run titles, log entry numbers) is not a requirement.

## Goals

1. Clean addresses for projects, theorems and runs.
2. A project page on QED, so names can link to QED instead of GitHub.
3. The theorem page of mockup 1.
4. One search component, used by the signed-out home, the signed-in home, explore and the header.
5. Result cards of mockup 2, with status option A.
6. The run page of mockup 3, and the runs list as a tab of the theorem page.
7. DOIs registered in production and used by Cite.

## Non-goals

- The visual identity of the copper hero (design.md). Only its search behaviour changes.
- A `qed reproduce` CLI command. The Reproduce menu shows the Lake commands and the record check
  until such a command exists.
- The GitHub-account profiles and the claim flow. The owner raised them. They get their own
  mockups after this work.
- Changes to verification, verdicts or attestations. This work only presents them.

## Anti-goals

- Anything that hides evidence. Shorter copy must not remove facts a reader needs to trust the
  verdict. Every fact that leaves the visible page stays one hover or one click away, and stays in
  the API, the Markdown copy and the JSON-LD.
- Relative dates without the absolute date available (hover and `datetime`).
- A page that needs JavaScript to read. Menus, tabs and copy buttons enhance server-rendered HTML
  (`<details>`, links, `<pre>`).
- Breaking `/api/v1` callers. The API is versioned.

## Constraints

AGENTS.md applies: WCAG 2.2 AA at 390 and 1280 px, light and dark, keyboard only; one stylesheet;
budgets as tests; every public page with canonical URL, title, description and structured data;
nothing unverified indexable; the writing rules. Parallel sessions are working on `main`: keep
changes in small pull requests from this branch's worktree.

## Approaches considered

**Addresses.**

- A. GitHub-shaped: `/{owner}/{repo}/{Decl.name}`. Readable, guessable, and the owner segment is
  already the profile (ADR 0051). Costs a routing change and moving profile tabs off
  `/{name}/{tab}`. **Chosen.**
- B. Short stable id plus name, `/t/7k3qd/total_swap_shift`. Simple routing, but the address says
  nothing about where the result comes from. Rejected.
- C. Keep slugs and only shorten the hash. Keeps the `t` and the noise. Rejected.

**Run details.** Raw step data folded into each step, as today, against grouped plain-language
steps with raw data behind a link. The second was approved.

**Status in lists.** A (one mark), B (equal squares, counted only), C (today's strip). The owner
approved the mockup showing A.

## Design

### 1. Addresses (ADR required: amends ADR 0004 and ADR 0051)

| Thing | Address |
| --- | --- |
| Profile (person or GitHub owner) | `/{owner}`, unchanged |
| Profile tabs | `/{owner}?tab=projects`, and so on, as on GitHub. Was `/{owner}/{tab}` |
| Project from a GitHub repository | `/{owner}/{repo}` |
| Lake project in a directory (ADR 0009) | `/{owner}/{repo}/{dir…}` |
| Theorem | `/{owner}/{repo}[/{dir…}]/{Decl.name}` |
| Project run list | `/{owner}/{repo}[/{dir…}]/-/runs` |
| Run | `/runs/{run}` |
| Theorem tabs | `?tab=runs`, `?tab=uses`, `?tab=used-by`, `?tab=discussion` |
| Native QED project (workspace) | `/{handle}/{project}`, same shape |
| Other hosts (GitLab and so on) | `/{host}/{path…}` under a reserved prefix the builder picks, for example `/src/gitlab.com/group/repo/Decl` |
| Badge | the theorem address plus `.svg` under `/badge/` |

Rules:

- Who owns `/{name}/…` follows ADR 0013: a handle that is a GitHub login belongs only to that
  GitHub account, and when a GitHub owner and a handle hold the same name, the GitHub owner wins,
  because GitHub's ownership is evidence. Native projects of a handle use the same first segment.
  A reserved name keeps its `/@{name}` form (ADR 0051) and so do its projects:
  `/@{name}/{repo}/…`. Every address is built in one place, next to `qed_core::read::owners::page`.
- Records with no owner and repository (batch statement pairs, `local-…` projects, projects without
  a `repo_key`) use the fallback `/p/{slug}/{Decl.name}`. `p` joins the reserved list. Native
  releases (`/r/{id}`) redirect to their project under the handle.
- A pair (a challenge statement and its solution) keeps the declaration name its theorem page uses
  today.
- Runs live at `/runs/{run}`, site-wide, because batch runs span projects. The run page's
  breadcrumb names its project. `runs` joins the reserved list. The project page's run list is
  `/{owner}/{repo}/-/runs`.
- A DOI names one statement (ADR 0002). `/doi/{doi}` already redirects to the theorem page while the
  theorem states it, and to the record otherwise (`pages/doi.rs`). Only the target address changes.
- Run titles come from data that exists, with no migration: the first run of a statement is
  "First verification"; a later run is "Re-check", or "Re-check on Lean {version}" when its
  toolchain differs from the run before; a failed run keeps the recorded `reason`.
- The theorem's Runs tab lists the runs the theorem page lists today.
- API v1 keeps `/api/v1/theorems/{project}/{*name}` unchanged and adds
  `/api/v1/theorems/by-path/{*path}`, which takes the page path. Theorem responses gain `path`
  and `url`. MCP tools that take a project and name also accept `path`.
- Owner and repository are lower case for case-insensitive hosts. Upper case redirects (308).
- A theorem address is resolved by the longest project directory that exists. The rest is the
  declaration name. `-` is never a Lean identifier, so `/-/` cannot be confused with a name.
- Run ids in addresses use the first 8 hex characters when they are unique across all runs, and
  more otherwise. The full id also works.
- Old addresses (`/t/…`, `/v/{id}`, `/r/{id}`, `/{owner}/{tab}`) redirect with 308. It costs
  little and keeps external links working.
- The page shows only the owner/repo/dir breadcrumb. The internal project slug stays as a database
  key and in API v1 responses.
- API v1 and MCP accept the new path form for theorems and projects. The old slug keeps working.
  The OpenAPI document and its test follow.
- The reserved-name list (ADR 0051) gains the new prefix. Sitemaps, canonical URLs, JSON-LD,
  feeds, OG images and IndexNow use the new addresses.

### 2. Project page

`/{owner}/{repo}` is a new page like a repository home: breadcrumb, name, description, the latest
run bar, a list of its verified results (search inside the project with the shared component),
fields, licence, the commit and "Source on GitHub" in the sidebar, and the runs at `/-/runs`. A
repository with several Lake projects lists them. Its exact content is the builder's call within
mockup 1's visual language.

### 3. Theorem page (mockup 1)

- Breadcrumb `owner / repo / dir`, all QED links. Title in mono with a status pill
  ("Verified", "Conditional", "Disproof verified").
- The docstring is the description line under the title and in the sidebar, with no label. A
  `title` gives "From the docstring in the source". Screen readers get a hidden "Docstring:" prefix.
- Actions on the right: **Copy** (Lean statement, Lean name, import line, Markdown for an agent,
  link), **Cite** (BibTeX, APA, RIS, CSL-JSON; uses the DOI when there is one, the canonical URL
  otherwise), **Reproduce** (Lake at the verified commit; check QED's record). Each menu works
  without JavaScript as a `<details>` disclosure. JavaScript adds copy buttons.
- Tabs: Statement, Runs (count), Uses (count), Used by (count), Discussion (count). Tabs are
  links, so each has an address.
- Statement tab: a box whose top bar is the latest run (result, "2 of 2 kernels accepted · 5
  advisory", run id, relative date with the absolute date on hover, number of runs). Under it, the
  module and line, Copy, "Fork in the editor", then the statement. One caption: QED checks the
  Lean statement. Then Axioms as chips, with one plain sentence when they are standard. Then Uses
  as rows, with the constants that have no page in one line.
- Model reviews keep their own section, labelled as opinions with model, version, prompt and date
  (ADR 0001).
- Sidebar **About**: description, fields as chips, Verified (date), Re-checked (date of the latest
  passing run, only when it differs), Lean version, licence, commit, "Source on GitHub" (the only
  external link). Then **DOI** with a copy button, **Badge** as a rendered preview with a
  Markdown / HTML / URL switch and one Copy button, and **For agents** (JSON, Markdown, MCP).
  Packages, verifier version and reused modules move to the run page.
- The kernel list leaves the theorem page. The latest run bar summarises it, and the run page has
  the detail.

### 4. One search component (mockup 2)

- One server-rendered partial and one script for the field and its suggestions, used by explore,
  the signed-in home, the header of every other page (compact) and the copper hero (its own size
  and colours, same behaviour). The signed-out home stays within its budgets.
- Suggestions: Theorems (name with the match highlighted, project, used-by count), Searches
  (completions), Search by Lean statement. Keyboard: arrows, Enter, Escape, and `/` to focus from
  anywhere outside a text field. ARIA combobox pattern, as in today's `site.js`.
- Enter on the field opens explore with results. Explore keeps live results and filters.
- Suggestions group a theorem name that exists in several projects by project, and show the
  project's owner/repo, never the slug.

### 5. Result cards and lists (mockup 2, option A)

- Status: one filled square and the status word, then one date (first verified). The re-check date
  is on hover. This applies to explore, feeds, profiles, the project page and suggestions.
- No docstring label, no "checked again", no "counted …" line, no Copy name button.
- Owner and repository link to QED's profile and project pages.
- The count line is "{n} verified Lean results" with no counted time.

### 6. Runs (mockup 3)

- Runs tab on the theorem page and `/-/runs` on the project page: one row per run with result,
  title, trigger, counted kernels as small equal squares, commit, duration and date.
- Run titles come from what the run records (first verification, scheduled re-check, push,
  toolchain change). No invented text. When nothing is recorded, the title is "Run" and the date.
- Run page: breadcrumb, result and title, a summary row (started, duration, commit, Lean, kernels,
  what it verified), and steps grouped as Build, Kernels and Evidence, each named in a plain
  sentence. Kernels carry a *counts* or *advisory* tag and one sentence on the difference. Logs open
  per step. Images, digests and raw step fields move behind "Container images and digests". The
  attestation hash, its copy button and "Verify it yourself" close the page.
- A step with no verdict in a passing run is shown as "No result. It does not affect the verdict."
  Why the live run's capture step ends with no verdict is checked separately and gets an issue if it
  is a bug.

### 7. DOIs

The code exists (`qed-doi`, ADR 0002). Production has no `QED_DOI_*` settings in `stubbi/cloud`.

- Owner steps: create the QED repository in DataCite Fabrica under member QAPM, with the domain
  `qedsquare.com`; store its password in 1Password.
- Repository steps: update ADR 0002 and `docs/dois.md` from `qed.so` to `qedsquare.com`; point DOI
  landing URLs at the new theorem addresses through `/doi/{doi}`; mint against the DataCite test
  system first, then production.
- `stubbi/cloud`: the secret and the `QED_DOI_*` environment of the worker and web.
- The page shows a DOI only once it is registered.

### 8. Documentation

AGENTS.md's Brand section says the kernel strip appears wherever status is shown. It changes:
lists show one square, and the per-kernel strip appears on run pages. design.md records the
approved decisions of this document, in its table, once each part ships.

## Order of work

1. Shared cleanup: search component, cards, dates, labels, count line. Owner links go to profiles.
2. Addresses and the project page, with redirects, API, MCP, sitemaps and the ADR.
3. Theorem page and runs: Copy, Cite and Reproduce menus, sidebar, runs tab, run page.
4. DOIs, after the owner step.

Each is one or more small pull requests with the review rounds AGENTS.md requires, and screenshots
before and after at 390 and 1280 px.

## Left to the builder

- The reserved prefix for non-GitHub hosts.
- Exact plain-language names for each step kind.
- The project page's content beyond what section 2 lists.
- How the header search collapses at 390 px.
- Light-theme colours for the new elements, from the existing tokens.
