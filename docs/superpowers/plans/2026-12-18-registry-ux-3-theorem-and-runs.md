# Registry UX, part 3: theorem page and runs. Implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The theorem page and the run page look and work like the approved mockups `theorem-v1.html` and `run-v1.html`.

**Architecture:** The same askama templates and view structs, reshaped. Menus are `<details>` disclosures that work without JavaScript; `site.js` adds copy buttons and closes menus on outside click and Escape. Tabs are links with `?tab=`, rendered by the server.

**Tech Stack:** Rust, axum, askama, sqlx; `web/static/site.css`, `web/static/site.js`; Playwright e2e `crates/qed-web/tests/e2e/check_site.py`.

**Spec:** `docs/superpowers/specs/2026-12-18-registry-ux-design.md`, sections 3, 6 and 8. Mockups in `docs/superpowers/specs/2026-12-18-registry-ux-mockups/`.

**Depends on:** part 2 (addresses: `qed_core::address`, `/runs/{prefix}`, the project page).

## Global Constraints

- AGENTS.md applies. Gate: `cargo fmt --all --check && cargo clippy --all-targets -- -D warnings`, the qed-web and qed-core tests (qed-verify does not build on macOS; CI runs it), `cargo deny check`. Database: `DATABASE_URL='postgres://qed@localhost/qed_web?host=/tmp/qed-dev-db-ux&port=5461'`.
- Every page that shows an entry shows its verification status and the date of the run behind it (AGENTS.md Rules).
- Model reviews stay a separate section, labelled as opinions with model, version, prompt version and date (ADR 0001).
- Titles, meta descriptions, JSON-LD contents and sitemap structure belong to the parallel SEO session. Change only the URLs and the markup of the page body. Leave the meta-building code where it is.
- WCAG 2.2 AA at 390 and 1280 px, light and dark, keyboard only. Everything readable without JavaScript.
- Radii (owner decision, design.md "Design system"): 2 px for controls (buttons, inputs, tags, chips, pills, code blocks, menu items), 3 px for containers (cards, boxes, menus, panels, the statement box, sidebar boxes); fully round only for avatars. Build the mockups' 6/8 px boxes and round pills at 3/2 px. Tabs: active 600 weight with a 2 px `--accent` underline, inactive muted.
- Writing rules of AGENTS.md. Commit subjects scoped, under 72 characters, ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. A conditional result and a disproof: the pill says "Conditional" or "Disproof verified". The extra axioms and the negation note stay visible on the Statement tab.
2. A theorem whose latest run failed while an earlier run passed: the latest run bar shows the failed run honestly, and the status still reflects the passing record, as today.
3. A theorem with no docstring, no DOI, no licence, no fields or no source line: the sidebar leaves those rows out, with no empty labels.
4. A run that is still in progress (`live`): the run page keeps its live updates through `/runs/{prefix}/events`.
5. Menus opened by keyboard: Escape closes them and returns focus to their button. Tab order follows the visual order.

---

### Task 1: Theorem page layout, sidebar and tabs

**Files:**
- Modify: `web/templates/theorem.html`, `crates/qed-web/src/pages/theorem.rs` (`TheoremPage` and its construction), `web/static/site.css` (the `.rc-*` theorem section)
- Test: `crates/qed-web/tests/site.rs` (theorem page tests) or a new `crates/qed-web/tests/theorem_page.rs`

**Interfaces:**
- Produces: `TheoremPage.tab: Tab` with `enum Tab { Statement, Runs, Uses, UsedBy, Discussion }`, parsed from `?tab=statement|runs|uses|used-by|discussion`. An unknown value means Statement. Each non-default tab's canonical is the theorem address without the query: one canonical per theorem, so tabs are not separate entries for search engines.
- Produces: `TheoremPage.latest: LatestRun { result_text, result_class, kernels_line, run_href, run_short, when_rel, when_abs, when_iso, runs_count }`. `kernels_line` is, for example, "2 of 2 kernels accepted · 5 advisory".

Layout, from `theorem-v1.html`:
- **Header.** Breadcrumb `owner / repo / dir`, all QED links from part 2. The name in mono, with a pill. The docstring as the description line. The action row with Copy, Cite and Reproduce (Task 2).
- **Tabs.** Statement, Runs (n), Uses (n), Used by (n), Discussion (n), as links with `aria-current="page"` on the current one.
- **Statement tab.**
  - A box topped by the latest run bar, then a sub-bar with the module and line, a Copy button and "Fork in the editor" (`/workspace?fork=…`), then the statement.
  - The caption: "QED checks the Lean statement. What it means in words is for the reader to judge."
  - Axioms as chips. When the only axioms are among `propext`, `Classical.choice` and `Quot.sound`, the line "Standard. No extra axioms and no `sorry`." Conditional axioms keep their meanings and statements.
  - Model reviews, unchanged in content.
  - Uses as rows (name, statement clipped, date), with constants that have no page in one line.
- **Other tabs.** Runs (Task 3), Uses (all rows, plus the "definitions from the same run" detail), Used by (rows, plus the related list), Discussion (the existing list and form).
- **Sidebar, About section.**
  - The description and the fields as chips.
  - "Verified {first date}" and "Re-checked {latest passing date}", the second only when the day differs.
  - "Lean {version}", the licence, the commit (short, linked to the run that verified it), and "Source on GitHub" (`data-source`, the only external link).
  - Then the DOI section (only when a DOI exists), the Badge section (Task 2) and "For agents": JSON, Markdown, and an MCP link to `/connect#mcp`.
  - Reported credit and the notice stay in About, worded as today.
- **Removed from the theorem page.** The kernel list section (the latest run bar and the run page carry it), "Check it yourself" (now the Reproduce menu), the Cite section (now the Cite menu) and the badge's Markdown and HTML blocks. Packages, reused modules and the verifier version move to the run page (Task 3).

- Docstrings are Markdown (SEO audit of 18 Dec found literal `**Alias**` and `### …` on theorem pages). Render them on the theorem page with the renderer the site already uses for Markdown, if there is one, with raw HTML disabled. Strip the Markdown markers to plain text in cards, suggestions and meta descriptions.

- [ ] **Step 1: Write the failing tests.** For a seeded verified theorem with a docstring containing `**Alias**` and a `### Heading` (the theorem page shows `<strong>Alias</strong>`, and cards show `Alias` without asterisks), and fields, licence, commit and two runs:
  - the page has the five tab links;
  - `?tab=runs` marks Runs with `aria-current`;
  - the latest run bar contains the kernels line and a link to `/runs/{prefix}`;
  - the sidebar has "Verified", "Re-checked", "Lean " and exactly one `href` to `github.com`, which carries `data-source`;
  - the page contains none of `Check it yourself`, `<h2 id="h-kernels">` or `author's docstring`;
  - a theorem with no docstring and no licence renders no empty `dd` or `li`.
  
  Separately, a conditional theorem shows the "Conditional" pill and its axiom meanings.
- [ ] **Step 2: Run them and see them fail.**
- [ ] **Step 3: Implement.** Reuse the visual language of the mockup with the existing tokens (`--paper`, `--surface`, `--ink`, `--rule`, `--good`, `--warn`). Supply light-theme values from the existing light tokens. Keep the stylesheet under its 80,000-byte budget by deleting the CSS this replaces.
- [ ] **Step 4: Run the tests and see them pass.** Then run `check_site.py --quick` on a theorem page at 320, 390 and 1280 px, light and dark (the long-name check included).
- [ ] **Step 5: Commit.** `feat(web): lay out the theorem page like a repository page`

### Task 2: Copy, Cite, Reproduce and Badge

**Files:**
- Modify: `web/templates/theorem.html`, `crates/qed-web/src/pages/theorem.rs` (`bibtex`, `plain_cite`, `check` and badge fields), `web/static/site.js`, `web/static/site.css`
- Test: the theorem page test file of Task 1; `check_site.py`

**Interfaces:**
- Consumes: Task 1's header action row.
- Produces:
  - **Copy menu.** A `<details class="menu">` whose `summary` reads "Copy". Its rows are buttons with `data-copy-text` (the text to copy) and a label: "Lean statement", "Lean name", "Import line" (`import {module}`), "For an agent (Markdown)" (the theorem's `.md` copy, fetched on click, or a link to it without JS), and "Link" (the canonical URL).
  - **Cite menu.** Tabs BibTeX, APA, RIS and CSL-JSON, each in a `<pre>` with a Copy button. All four come from one `Citation` struct in `theorem.rs`. When a DOI exists, every format carries it and the BibTeX key is the DOI suffix. Without a DOI, they use the canonical URL.
  - **Reproduce menu.** Tabs "Lake" and "Check QED's record". Each holds one or two commands of at most one line each, with Copy buttons, taken from today's `check` text: clone and checkout; `cd {dir} && lake build {module} && lake env leanchecker {module}`; and the attestation `curl … | sha256sum` with its expected hash shown. Then a link "All steps, with comments" to the run page's Reproduce section, which holds today's full commented `check` text, moved there.
  - **Badge section.** The rendered badge image, a three-way switch Markdown / HTML / URL (radio inputs, so it works without JS), and one Copy button that copies the selected form.

- [ ] **Step 1: Write the failing tests.**
  - The page contains three `<details class="menu"` elements with summaries Copy, Cite and Reproduce.
  - The Copy menu's "Import line" row has `data-copy-text="import {module}"`.
  - BibTeX contains `doi = {` when a DOI row is seeded, and `url = {` otherwise.
  - The RIS citation starts with `TY  -`.
  - CSL-JSON parses as JSON with `"type"`.
  - The Reproduce menu contains `lake env leanchecker`.
  - The badge switch has three radio inputs.
  - `check_site.py`: open each menu with the keyboard (focus its summary, press Enter), press Escape, and check that focus returns to the summary.
- [ ] **Step 2: Run them and see them fail.**
- [ ] **Step 3: Implement.** In `site.js`, close an open `details.menu` on outside click and on Escape, returning focus to its summary. Copy buttons announce "Copied" through the existing live region pattern. Do not add a library.
- [ ] **Step 4: Run the tests and see them pass,** plus `check_site.py --quick` on the theorem page.
- [ ] **Step 5: Commit.** `feat(web): add Copy, Cite and Reproduce menus to theorem pages`

### Task 3: Runs list and run page

**Files:**
- Modify: `web/templates/run.html`, `crates/qed-web/src/pages/run.rs`, `web/templates/theorem.html` (Runs tab), `crates/qed-web/src/pages/theorem.rs` (runs rows), the project runs list from part 2, `web/static/site.css`
- Test: `crates/qed-web/tests/live_run.rs`, `running_run.rs`, `run_environment.rs`, the theorem page test file

**Interfaces:**
- Produces: `fn run_title(prev_toolchain: Option<&str>, this_toolchain: &str, is_first: bool, result: &str, reason: Option<&str>) -> String`. It returns "First verification", "Re-check", or "Re-check on Lean {version}" (when the toolchain differs from the previous run), and for a failed run, the recorded reason when there is one. It is used by the Runs tab, the project runs list and the run page `h1`.
- Produces: `fn step_label(kind_and_name: &str) -> (Group, String)`, with `enum Group { Build, Kernels, Evidence }`. It maps each step name the verifier records to a plain sentence:

| Recorded step | Group | Label |
| --- | --- | --- |
| `Fetch: …` | Build | `Fetched the source at {commit7}` |
| `Build: …` | Build | `Built the project with Lake` |
| `Check: modules` | Build | `Checked the compiled modules` |
| `Export: …` | Build | `Exported the compiled environment` |
| `Analyze` | Build | `Read the statements and their axioms` |
| `Kernel: {k}-{v}` | Kernels | the kernel's display name and version, as `marks` already names them |
| `Observe: …` | Evidence | `Recorded the packages used` |
| `Measure: …` | Evidence | `Hashed the Lake files` |
| `Capture: …` | Evidence | `Captured a package snapshot` |
| `Seal` | Evidence | `Sealed the attestation` |
| anything else | Evidence | the recorded name unchanged |

  Read `crates/qed-verify` and the step names in `run.rs` tests to complete the table for step kinds it misses. Unknown kinds fall through to the last row.

Run page layout, from `run-v1.html`:
- breadcrumb to the project and, when the run verified exactly one listed theorem, to that theorem;
- result and title;
- a summary row: Started (absolute, ISO in `datetime`), Duration, Commit, Lean, Kernels ("2 of 2 accepted · 5 advisory"), and Result ("This run verified {n} theorems", linked to the project page filtered to the run);
- groups Build, Kernels and Evidence. Each group's header shows the group status and total time. Each step row shows a status, the label, a short detail and the duration. Each step is a `<details>` holding its log, Find, Copy and Download, as today. Kernel rows carry a "counts" or "advisory" tag, and the Kernels group ends with one sentence: "Counted kernels decide the verdict. Advisory kernels run for comparison and never change it.";
- a step with no verdict in a passing run reads "No result. It does not affect the verdict.";
- the Attestation box (hash, copy, "Verify it yourself", JSON);
- "Container images and digests" as one `<details>` holding the image digests, commands, outputs, artifacts and the verifier version that today sit in each step;
- independent runs (witnesses), unchanged in content, below it;
- the Reproduce section: the full commented check text moved from the theorem page.

- [ ] **Step 1: Write the failing tests.**
  - `run_title` unit tests: first run, a later run on the same toolchain, a later run on a new toolchain, and a failed run with a reason.
  - `step_label` unit tests for every row of the table.
  - Page tests: the run page has three group headings Build, Kernels and Evidence. It contains "Fetched the source at" and the counts/advisory tags. No step summary contains `sha256:` (digests live in the details). The live run still subscribes to `/runs/{prefix}/events`.
  - The theorem's Runs tab lists rows with titles from `run_title`.
- [ ] **Step 2: Run them and see them fail.**
- [ ] **Step 3: Implement.** Keep the live-run script working: it finds step rows by id, so keep each step's `id` anchor (`step-{n}`) and the `#step-4-L120` deep links.
- [ ] **Step 4: Run the tests and see them pass,** then run `check_site.py --quick` on a run page.
- [ ] **Step 5: Commit.** `feat(web): group run steps and name them in plain words`

### Task 4: Record and ship

- [ ] **Step 1:** In `design.md`, add Approved rows for the theorem page layout, the Copy, Cite and Reproduce menus, and the run page. Update AGENTS.md Brand if the strip's uses changed again.
- [ ] **Step 2:** Run the whole gate. Take before and after screenshots at 390 and 1280 px, light and dark, of a theorem page (each tab and each open menu) and a run page.
- [ ] **Step 3:** Rebase on `origin/main`, then ship with `scripts/ship.sh <branch>` and the review rounds. After the deploy, check a live theorem page and run page by hand. Tell the SEO session ("Qedsquare.com SEO metadata") that part 3 merged.
