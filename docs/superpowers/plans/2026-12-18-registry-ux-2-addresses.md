# Registry UX, part 2: clean addresses and the project page. Implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every project, theorem and run has a readable address (`/stubbi/qed-examples/total_swap_shift`). Every name on the site links to a QED page.

**Architecture:** One stored column, `projects.address`, holds each project's path (`stubbi/qed-examples/registry-final`). A database trigger sets it, so SQL is the only place the rule lives. Every link is built from it by `qed_core::address`. A single catch-all route at `/{first}/{*rest}` resolves a path by the longest project address that exists. The rest is the declaration name or a `-/` sub-page.

**Tech Stack:** Rust, axum, askama, sqlx with checked queries, PostgreSQL migrations in `migrations/`.

**Spec:** `docs/superpowers/specs/2026-12-18-registry-ux-design.md`, sections 1 and 2.

**Research map:** `.superpowers/research/addresses-map.md` in the worktree lists every builder, route and test that uses `/t/`, `/v/`, `/r/` and profile tabs, with file and line.

## Global Constraints

- AGENTS.md applies. Gate: `cargo fmt --all --check && cargo clippy --all-targets -- -D warnings && cargo test --all && cargo deny check`. Database: `DATABASE_URL='postgres://qed@localhost/qed_web?host=/tmp/qed-dev-db-ux&port=5461'`.
- Schema changes are additive migrations. Number new ones after the highest on `origin/main` at the time of writing, and renumber when rebasing if main moved.
- Old addresses answer 308 to the new ones. Nothing that worked returns 404.
- `/api/v1` callers keep working. Fields are added, never removed.
- Names reserved in `qed_core::names::RESERVED` only grow. The test `every_top_level_route_is_reserved` stays green.
- Who owns a name follows ADR 0013: when a GitHub owner and a QED handle could take the same project address, the GitHub repository wins, and the other project gets the fallback.
- Commit subjects: imperative, under 72 characters, scoped. End each commit message with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- After rebasing on the SEO branch (`docs/seo-rules`): build page meta with `Meta::new(..).in_context(..)` and `page_title`; new pages (project page, run page at `/runs/…`) must pass `tests/common/mod.rs` `check_head`. Do not change existing title or description strings.
- Work only in `/Users/jannesstubbemann/repos/qed-wt-ux`.

## Review Focus

1. Declaration names with dots, unicode and `«»` quoting, and names that also look like a directory (`registry-final`). The longest existing project address decides.
2. Upper case in the owner or repo (`/Stubbi/QED-examples/…`) redirects 308 to lower case. Declaration names keep their case.
3. A reserved owner login (`/@explore/repo/Decl`) resolves, and `/explore/...` keeps serving QED's page.
4. A `.md` suffix on any new theorem address serves the Markdown copy, as `/t/…/{name}.md` does today.
5. A run prefix that matches two runs shows both as links. Neither is picked silently.

---

### Task 1: The address of a project

**Files:**
- Create: `migrations/NNNN_project_addresses.sql`
- Create: `crates/qed-core/src/address.rs` (export it in `crates/qed-core/src/lib.rs`)
- Test: `crates/qed-core/src/address.rs` (unit tests), `crates/qed-core/tests/` or the crate's database test module (follow how `db/registry.rs` tests use the database)

**Interfaces:**
- Produces, in SQL:
  - `projects.address text not null` with a unique index.
  - A function `project_address(repo_key text, slug text, owner_id uuid) returns text`, and a `before insert or update of repo_key, slug, owner_id` trigger that sets `address`.
  - The migration backfills every existing row.
- Produces in Rust (`qed_core::address`):
  - `pub fn project_path(address: &str) -> String`: the page path, `"/" + address`, with the first segment written as `@{seg}` when `crate::names::is_reserved(seg)`. Every segment is percent-encoded with the encoder `util::seg` already uses (move it to `qed_core` if needed).
  - `pub fn theorem_path(address: &str, name: &str) -> String`: `project_path(address) + "/" + name`.
  - `pub fn run_path(id: Uuid) -> String`: `"/runs/" + first 8 hex characters of id.simple()`.
  - `pub fn project_runs_path(address: &str) -> String`: `project_path(address) + "/-/runs"`.

The rule `project_address` implements, first match wins:

| Project | Address |
| --- | --- |
| `repo_key = 'github.com/{o}/{r}'` | `{o}/{r}` |
| `repo_key = 'github.com/{o}/{r}//{dir}'` | `{o}/{r}/{dir}` |
| other `repo_key` without `//` (another host, `{host}/{path}`) | `src/{host}/{path}` |
| other `repo_key` with `//{dir}` | `src/{host}/{path}/{dir}` |
| no `repo_key`, `owner_id` is an identity with handle `qed:{a}` | `{a}/{slug}` |
| anything else, including `file:` keys | `p/{slug}` |

If the computed address is already taken by another row, the trigger uses `p/{slug}`. Slugs are unique, so `p/{slug}` always is.

- [ ] **Step 1: Write the failing tests.**
  - Unit: `project_path("stubbi/qed-examples")` returns `"/stubbi/qed-examples"`. `project_path("explore/x")` returns `"/@explore/x"`. `theorem_path("stubbi/qed-examples/registry-final", "total_swap_shift")` returns `"/stubbi/qed-examples/registry-final/total_swap_shift"`. `run_path` of `d88c56c2-2f6f-4bf8-a475-a901e8673f15` returns `"/runs/d88c56c2"`. A name with a space or `«»` is percent-encoded the same way `/t/` addresses encode it today.
  - Database: insert one project for each row of the table, plus a native project whose `{a}/{slug}` equals an existing GitHub address. Assert each `address`. Assert that the colliding native project gets `p/{slug}`.
- [ ] **Step 2: Run them and see them fail.**
- [ ] **Step 3: Implement the migration and the module.** Check whether `p` and `src` are in `RESERVED`, and add them if not (`runs` too; Task 4 needs it). A handle that is already taken and now reserved keeps working through `/@{name}`, as ADR 0051 says.
- [ ] **Step 4: Run them and see them pass,** then run the whole gate.
- [ ] **Step 5: Commit.** `feat(core): give every project an address`

### Task 2: Resolve paths and serve theorems at their address

**Files:**
- Create: `crates/qed-core/src/read/resolve.rs`
- Modify: `crates/qed-web/src/lib.rs` (routes near lines 154-263; `root_file`, `profile_tab`)
- Modify: `crates/qed-web/src/pages/theorem.rs` (`get`, `inner`), `crates/qed-core/src/read/theorems.rs` (`detail`)
- Modify: `crates/qed-web/src/pages/profile/mod.rs` (`Sub::path`, `parse`), `web/templates/home_signed_in.html:23`
- Test: `crates/qed-web/tests/addresses.rs` (new)

**Interfaces:**
- Consumes: Task 1.
- Produces:
  - `pub enum Resolved { Project { id: Uuid, address: String }, Theorem { project_id: Uuid, address: String, name: String }, ProjectRuns { id: Uuid, address: String } }`.
  - `pub async fn resolve(pool: &PgPool, segments: &[&str]) -> sqlx::Result<Option<Resolved>>`. It strips a leading `@` from the first segment. It looks up all prefixes of at most 8 segments with one query (`where address = any($1)`), taking the longest match. Then it reads the remainder: empty means Project, `-/runs` means ProjectRuns, anything else is a theorem name joined with `/`.
  - `theorems::detail_by_project(pool, project_id, name)`, used by the theorem page. The page computes canonical, OG and badge URLs from `address`.

Routing:
- Keep the static routes. Replace `/{page}/{tab}` and `/{page}/avatar/{file}` with one `/{first}/{*rest}` handler.
- Its order:
  1. `rest == "avatar/{file}"` goes to `avatar::serve`.
  2. Otherwise `resolve`, then one of the theorem page, the project page (Task 4) or the project runs list (Task 4).
  3. Otherwise 404 with the existing not-found page.
- Profile tabs move to `/{name}?tab=results|projects|certificates|…`. `profile::get` reads `tab`. `cite.bib`, `cite.json` and `feed.xml` stay as file paths `/{name}/cite.bib` and so on: the handler checks them before `resolve`.
- The old addresses redirect 308:
  - `/{name}/{tab}` for a known tab goes to `/{name}?tab={tab}`.
  - `/t/{project}/{*name}`, including `.md`, goes to the theorem's address (look up the old slug).
  - `/badge/{project}/{*name}` and `/og/t/{project}/{file}` keep working, and new routes `/badge/{*path}.svg` and `/og/{*path}.png` are added. Pick the exact OG form and say it in the report.
- `.md` on a theorem address serves its Markdown.
- Upper-case owner or repo redirects to lower case.

- [ ] **Step 1: Write the failing tests** in `tests/addresses.rs`, against seeded projects for a GitHub repo, a repo directory, a reserved owner, a native project and a `p/` project:
  - each theorem address returns 200, with `<link rel="canonical" href="{origin}{address}">`;
  - a declaration name containing a dot, and one equal to a directory name of another project, resolves correctly;
  - `/t/{slug}/{name}` and `/t/{slug}/{name}.md` return 308 to the new address;
  - `/Stubbi/QED-examples/x` returns 308 to lower case;
  - `/{handle}/projects` returns 308 to `/{handle}?tab=projects`, which returns 200;
  - `/{handle}/avatar/{file}` still serves;
  - a path that matches no project returns 404 with the not-found page.
- [ ] **Step 2: Run them and see them fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run them and see them pass,** together with `profile.rs`, `site.rs` and `learn.rs`. Update the address assertions in those tests to the new form; never weaken them.
- [ ] **Step 5: Commit.** `feat(web): serve theorems at owner/repo addresses`

### Task 3: Every link uses the new addresses

**Files:**
- Modify: every builder in the research map's "Theorem URL builders" line, and the queries that feed them, so that they select `p.address`.
- Remove: `util::slug_path` and `util::theorem_path` once they have no callers. The `/t/` redirect does its own lookup.
- Modify: `crates/qed-core/src/db/batch_publications.rs:39,156` (the stored `/t/{slug}`; also return the new address in the API, additively)
- Modify: the owner and repository links in cards and the theorem page (`pages/mod.rs:247 repository`, `read/owners.rs of`). The repository now links to `project_path(address)`, never to GitHub. The only external source link is the sidebar "Source" link on the theorem page.
- Test: the existing tests named in the research map

**Interfaces:**
- Consumes: `qed_core::address::{theorem_path, project_path}`.

- [ ] **Step 1: Write the failing test.** In `tests/addresses.rs`, render `/explore`, the signed-in home, a profile, a theorem page, `/feed.xml`, `/sitemap.xml` (and one theorem sitemap), `/llms.txt`, `/data/theorems.jsonl` and the MCP `resources/list`. Assert that none contains `/t/`. Assert that each contains the new theorem address of a seeded theorem. Assert that no card or theorem-page `href` points to `github.com`, except one element with `data-source` on the theorem page.
- [ ] **Step 2: Run it and see it fail.**
- [ ] **Step 3: Replace every builder.** Work through the research map line by line. Grep `"/t/"` and `slug_path` at the end; only the redirect remains.
- [ ] **Step 4: Run the whole gate.**
- [ ] **Step 5: Commit.** `refactor(web): build every link from project addresses`

### Task 4: Runs and the project page

**Files:**
- Create: `crates/qed-web/src/pages/project.rs`, `web/templates/project.html`
- Modify: `crates/qed-web/src/lib.rs` (`/runs/{id}` and its sub-routes; `/v/...` redirects), `crates/qed-web/src/pages/run.rs`, every `/v/` builder in the research map, `web/templates/run.html:4,10`
- Create: a migration with an index for run prefixes: `create index … on verifications ((replace(id::text,'-','')) text_pattern_ops)`, or an equivalent that keeps the prefix lookup an index scan
- Test: `crates/qed-web/tests/addresses.rs`, `live_run.rs` and the other `/v/` tests

**Interfaces:**
- Consumes: `address::run_path`, `address::project_runs_path`, `Resolved::Project` and `Resolved::ProjectRuns`.
- Produces: `/runs/{prefix}` (at least 8 hex characters, or the full UUID with or without hyphens), `/runs/{prefix}/events`, `/runs/{prefix}/attestation.json`, `/runs/{prefix}/steps/{n}/log.txt`. `/v/{id}…` redirects 308 to the same sub-path. A prefix matching several runs returns 300 with a list of links. The project page renders `project.html`.

Project page content, from the spec's section 2, in the visual language of the mockup `theorem-v1.html`:
- breadcrumb `owner / repo [/ dir]` and the name;
- the description;
- the latest run bar;
- the project's verified results as cards (`parts/explore_card.html`), paged with a cursor;
- sidebar: licence, commit, fields, and "Source on GitHub" (the only external link);
- the other Lake projects of the same repository, if any;
- a link to `/-/runs`, which lists runs newest first with result, date, duration and Lean version.

Title, meta description, canonical and JSON-LD (`SoftwareSourceCode` with `codeRepository`) as AGENTS.md's SEO rule requires. Nothing unverified is indexable: a project with no verified result gets `noindex`.

- [ ] **Step 1: Write the failing tests:**
  - `/runs/d88c56c2` (seed a run with that id) returns 200;
  - `/v/{full id}/steps/1/log.txt` returns 308 to `/runs/d88c56c2/steps/1/log.txt`;
  - two seeded runs sharing their first 8 hex characters return 300, listing both;
  - `/{owner}/{repo}` returns 200 with the project's result names, canonical and JSON-LD;
  - `/{owner}/{repo}/-/runs` lists the seeded run;
  - a project with no verified result has `noindex`.
- [ ] **Step 2: Run them and see them fail.**
- [ ] **Step 3: Implement.** Add `runs` to `RESERVED` if Task 1 did not.
- [ ] **Step 4: Run the whole gate.** Run `check_site.py --quick` over the new project page at 320, 390 and 1280 px.
- [ ] **Step 5: Commit.** `feat(web): add project pages and short run addresses`

### Task 5: Native releases, the CLI and the API

**Files:**
- Modify: `crates/qed-web/src/native.rs:284,338`, `crates/qed-web/src/workspace.rs:280,487`, `crates/qed-web/src/proof_graph.rs:18,98`, `crates/qed-web/src/pages/explore.rs:851`, `web/templates/workspace_draft.html:29`
- Modify: `crates/qed-cli/src/hosted.rs:201` and its tests at 318-346 (accept the new address as well as `/r/`)
- Modify: `crates/qed-web/src/api.rs` (`theorem_ref`, `get_theorem`), `crates/qed-web/src/lib.rs:66`, `crates/qed-web/src/openapi.rs`, `crates/qed-web/src/mcp.rs` (tools that take a project and name; the resource template at `:825`; `read_resource` at `:836`)
- Test: `crates/qed-web/tests/native.rs`, `openapi.rs`, and the MCP tests (find them with `grep -rln "tools/call" crates/qed-web/tests`)

**Interfaces:**
- Produces:
  - `GET /api/v1/theorems/by-path/{*path}`, which takes a page path without the leading slash.
  - Every theorem object in the API gains `path` (the page path) next to `url`, which now holds the new address.
  - MCP tools that take `project` and `name` also accept `path`.
  - `/r/{id}` redirects 308 to the native project's address, and `/r/{id}/theorems/{*name}` to the theorem's.

- [ ] **Step 1: Write the failing tests:**
  - `by-path` returns the same body as the slug route, for a theorem in a repo directory;
  - `path` and `url` are present;
  - the OpenAPI test passes with both documented;
  - an MCP `get_theorem` call with `path` returns the theorem;
  - `/r/{id}` returns 308 to `/{handle}/{project}`;
  - `qed-cli` parses a new-style URL.
- [ ] **Step 2: Run them and see them fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the whole gate.**
- [ ] **Step 5: Commit.** `feat(api): address theorems by page path`

### Task 6: Record the decision

**Files:**
- Create: `docs/decisions/NNNN-readable-addresses.md` (the next free number on `origin/main`). It amends ADR 0004 and ADR 0051, and records the table and rules of spec section 1 and the trigger as the one source of the rule.
- Modify: `docs/decisions/0002-*.md` and `docs/dois.md`: replace `qed.so` with `qedsquare.com`, and say that DOIs resolve to the theorem address.
- Modify: `docs/` pages that show `/t/` addresses (grep `"/t/"` in `docs/` and `skill/qed/SKILL.md`)

- [ ] **Step 1: Write the ADR and the doc changes.** Follow the writing rules, then grep for em dashes and banned words.
- [ ] **Step 2: Commit.** `docs(decisions): record readable addresses`

### Task 7: Ship part 2

- [ ] **Step 1:** Run the whole gate.
- [ ] **Step 2:** Rebase on `origin/main`. Renumber the migrations if main added some.
- [ ] **Step 3:** Ship with `scripts/ship.sh <branch>` (read `docs/deployment.md`). After the deploy, check on `qedsquare.com`:
  - `/t/github-stubbi-qed-examples-registry-final-ad988e62e4a4/total_swap_shift` answers 308 to `/stubbi/qed-examples/registry-final/total_swap_shift`, which answers 200;
  - `/stubbi/qed-examples` answers 200;
  - `/runs/d88c56c2` answers 200.
