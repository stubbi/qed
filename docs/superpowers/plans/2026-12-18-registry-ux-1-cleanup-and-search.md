# Registry UX, part 1: shared cleanup and one search. Implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every list shows status as one mark and one date, without self-describing labels. Every page searches with the same field and suggestions.

**Architecture:** Server-rendered askama templates in `web/templates`, view structs in `crates/qed-web/src/pages`, one stylesheet `web/static/site.css`, one script `web/static/site.js`. The combobox already in `site.js` (`initSuggest`) becomes the one search behaviour, attached to every `input[data-suggest]`. A new partial renders the field.

**Tech Stack:** Rust (axum, askama, sqlx), plain JS (no framework), Playwright e2e in `crates/qed-web/tests/e2e/check_site.py`.

**Spec:** `docs/superpowers/specs/2026-12-18-registry-ux-design.md`, sections 4, 5 and 8; mockup `docs/superpowers/specs/2026-12-18-registry-ux-mockups/search-v1.html`.

## Global Constraints

- AGENTS.md applies in full. Commands: `cargo fmt --all --check && cargo clippy --all-targets -- -D warnings`, `cargo test --all` (database tests need `DATABASE_URL`; `scripts/dev-db.sh` starts one).
- WCAG 2.2 AA at 390 and 1280 px, light and dark, keyboard only. Pages work without JavaScript.
- Writing rules of AGENTS.md: no em-dash asides, no banned words. Grep the diff for them.
- Commit subjects: imperative, under 72 characters, scoped (`feat(web): …`). End each commit message with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Budgets in `crates/qed-web/tests/landing.rs` stay green: home HTML < 16,384 bytes; stylesheet < 80,000 bytes.
- Work only in the worktree `/Users/jannesstubbemann/repos/qed-wt-ux`, branch `feat/registry-ux-iteration`. Other sessions use other worktrees.

## Review Focus

1. A Lean name of 190 characters in a card or a suggestion at 320 and 390 px must not scroll the page sideways. `check_site.py` already covers cards; Task 2 adds the header field to the pages it visits.
2. Typing `/` inside any text field types a slash. Only outside text fields does it focus the search.
3. With JavaScript off, the header field and the hero field submit `GET /explore?q=…`.
4. The same name in two projects shows two suggestions, each with its `owner/repo`, never a slug (Task 3).
5. An open statement shows no verified mark, and a conditional result shows "Conditional" with the conditional style (Task 1).

---

### Task 1: One status mark, one date, no self-describing labels

**Files:**
- Modify: `crates/qed-web/src/pages/explore.rs` (`Card`, its construction near line 450, `counted` near line 617)
- Modify: `crates/qed-web/src/pages/feed.rs` (`counted`, line 186 and 612)
- Modify: `web/templates/parts/explore_card.html`, `web/templates/parts/explore_body.html`, `web/templates/home_signed_in.html`, `web/templates/theorem.html` (the two "author's docstring" labels only)
- Modify: `web/static/site.css` (card status), `web/static/site.js` (remove the `.xp-copy` handling if it becomes dead)
- Test: `crates/qed-web/tests/explore.rs`, `crates/qed-web/tests/follows.rs` or whichever test renders the signed-in home

**Interfaces:**
- Produces: `Card.rerun_title: Option<String>`, text for the `title` of the date, for example `"Verified 9 Dec 2026, re-checked 15 Dec 2026"`. `Card.strip` and `Card.copy_id` are removed. The card's status is rendered as `<span class="xp-st{ cond}"><i class="xp-mark" aria-hidden="true"></i>{status}</span>`. Open statements render no `<i>`.

- [ ] **Step 1: Write the failing tests.** In `tests/explore.rs`, render `/explore` with a seeded verified theorem that has a docstring and two runs on different days, a conditional one and an open statement. Assert the HTML:
  - contains none of `author's docstring`, `checked again`, `counted <time`, `Copy name`, `class="strip`;
  - contains `class="xp-mark"` for the verified and the conditional card, and not for the open statement;
  - contains `title="Verified ` followed by `, re-checked ` for the theorem with two run days;
  - shows the docstring in an element with `title="From the docstring in the source"` and a visually hidden `Docstring: ` prefix.
  Add the same "no `counted <time`" assertion for the signed-in home's registry count, and for `/explore`'s count line.
- [ ] **Step 2: Run them and see them fail.** `cargo test -p qed-web --test explore` fails on the first assertion.
- [ ] **Step 3: Implement.** Remove `strip`, `copy_id`, `rerun` and `counted` from the views and templates. Add `rerun_title`. Render the date as `<time datetime="{iso}" title="{rerun_title}">{date}</time>`. The mark is an 8 px filled square in `--good`. Conditional uses an outlined square in `--warn`. Disproof keeps its "Disproof of" prefix. The docstring line is `<p class="xp-doc" title="From the docstring in the source"><span class="sr-only">Docstring: </span>{doc}</p>`. The theorem page gets the same treatment for its title line and its docstring block. Delete CSS and JS that no longer has a user. The kernel strip stays where it is used outside lists: the theorem page, the run page, about and connect.
- [ ] **Step 4: Run the tests and see them pass.** `cargo test -p qed-web --test explore` and the home test pass. Then `cargo fmt --all --check && cargo clippy --all-targets -- -D warnings`.
- [ ] **Step 5: Commit.** `feat(web): show one status mark and one date in lists`

### Task 2: One search field everywhere

**Files:**
- Create: `web/templates/parts/search.html`
- Modify: `web/templates/explore.html`, `web/templates/home_signed_in.html`, `web/templates/parts/document_header.html`, `web/templates/home.html`
- Modify: the `Chrome` struct that layouts read (find it with `grep -rn "pub struct Chrome" crates/qed-web/src`): add `header_search: bool`
- Modify: `web/static/site.js` (`initSuggest` near line 217, and its one caller near line 471), `web/static/site.css`
- Modify: `crates/qed-web/src/pages/home.rs` and `web/templates/home.html`: load `{{ chrome.js }}` with `defer` on the copper home
- Test: `crates/qed-web/tests/site.rs`, `crates/qed-web/tests/landing.rs`, `crates/qed-web/tests/e2e/check_site.py`

**Interfaces:**
- Produces: the partial `parts/search.html`, included with the askama variables `search_id: &str`, `search_size: &str` (`"main"`, `"header"` or `"hero"`), `search_value: &str` and `search_keep: &[(String, String)]`. The input has `name="q"`, `type="search"`, `data-suggest`, the placeholder `Search theorems`, and a visible `/` hint (a `kbd`, `aria-hidden="true"`) for the main and header sizes. The form is `action="/explore" method="get" role="search"`.
- Produces in `site.js`: `initSuggest(input, pick)` runs for every `input[data-suggest]`. The default `pick` opens `url` for a theorem or a field, and submits the form for a search or a statement search. Explore passes its own `pick`, as today.
- Produces: `Chrome.header_search`. It is true on every document page except `/explore` and the signed-in home, which have the main field.

- [ ] **Step 1: Write the failing tests.**
  - `tests/site.rs`: `/about` contains exactly one `data-suggest` input inside `<header`. `/explore` and the signed-in home contain exactly one `data-suggest` input, and it is not in the header.
  - `tests/landing.rs`: the copper home's input has `data-suggest`, the page references `chrome.js` once, and the existing budgets hold.
  - `check_site.py`: on `/about` at 1280 px, press `/` and check that the header field has focus. Type `nat` and check that a `[role=listbox]` with at least one `[role=option]` appears. Press Escape and check that it closes. In a page's textarea (the discussion form on a theorem page), type `/` and check that the textarea's value ends with `/`.
- [ ] **Step 2: Run them and see them fail.** `cargo test -p qed-web --test site --test landing` fails.
- [ ] **Step 3: Implement the partial and wire every page to it.**
  - Header size: 30 px tall and at most 320 px wide on desktop. Below 600 px it collapses to a search icon link to `/explore` (builder's call, spec section "Left to the builder").
  - Hero size: keeps the hero's look and tokens from design.md, and gets the suggestion box styled for the light hero surface.
  - Make the `/` key handler global in `site.js`. Ignore it when `event.target` is an input, a textarea, a select or contenteditable, or when a modifier key is down.
  - Keep `landing.js` handling the hero's example hints. It must not fight the combobox over focus or `aria-*`.
- [ ] **Step 4: Run the tests and see them pass.** Run the cargo tests. Then run `check_site.py --quick` against `scripts/dev.sh` (needs Chrome and Playwright) and fix every failure at 320, 390 and 1280 px, light and dark.
- [ ] **Step 5: Commit.** `feat(web): use one search field and suggestions on every page`

### Task 3: Suggestions name the project, not its slug

**Files:**
- Modify: the suggest handler (`api::suggest`, `crates/qed-web/src/api.rs`) and its response type in `crates/qed-web/src/responses.rs`
- Modify: `web/static/site.js` (the suggestion row, near line 290)
- Test: the existing suggest test (find it with `grep -rln "api/v1/suggest" crates/qed-web/tests`), `crates/qed-web/tests/openapi.rs`

**Interfaces:**
- Produces: each item of `theorems` in `/api/v1/suggest` gains `project_name: String`, the `owner/repo[/dir]` that pages show. The change is additive; `project` stays.

- [ ] **Step 1: Write the failing test.** Seed two projects, each with a theorem named `total_swap`. `GET /api/v1/suggest?q=total_sw` returns both, with distinct `project_name` values equal to their display names, for example `stubbi/qed-examples/registry-client`. The OpenAPI test passes with the new field documented.
- [ ] **Step 2: Run it and see it fail.**
- [ ] **Step 3: Implement.** Add the field from the project's display name, the same value `super::repository` shows on cards. In `site.js`, render a theorem row as the name with the typed part highlighted, then `project_name` in a muted span, then the used-by count. This matches the mockup.
- [ ] **Step 4: Run the tests and see them pass,** together with `cargo test -p qed-web --test openapi`.
- [ ] **Step 5: Commit.** `feat(web): name the project in theorem suggestions`

### Task 4: Record the decisions

**Files:**
- Modify: `design.md` (decision table, and the "Search hierarchy" and "Design beyond the hero" rows)
- Modify: `AGENTS.md` (Brand section)

- [ ] **Step 1: Edit.**
  - In `design.md`, add these Approved rows:
    - **One search component:** the same field and suggestions on the hero, explore, the signed-in home and the header; `/` focuses it.
    - **Status in lists:** one square and the status word; the re-check date on hover.
    - **Provenance on hover:** no visible labels such as "author's docstring".
  - In `AGENTS.md` Brand, replace "the strip of kernel verdicts with one square per kernel of the run (…)" with wording that keeps the per-kernel strip for run pages and a theorem's run detail. Lists, cards and suggestions show a single square for the status. Keep the rest of the paragraph, including the advisory rule, which applies wherever the strip appears.
- [ ] **Step 2: Check the writing rules.** Grep the diff for em dashes and the banned words. None found.
- [ ] **Step 3: Commit.** `docs(design): record one search and one status mark`

### Task 5: Ship part 1

- [ ] **Step 1:** Run the full gate: `cargo fmt --all --check && cargo clippy --all-targets -- -D warnings && cargo test --all && cargo deny check`. Everything passes.
- [ ] **Step 2:** Take screenshots before (production) and after (local) at 390 and 1280 px, light and dark, of `/explore?q=nat`, `/about` with the header suggestions open, and the copper home with suggestions open.
- [ ] **Step 3:** Rebase on `origin/main` and open the pull request with `scripts/ship.sh feat/registry-ux-iteration` (read `docs/deployment.md` first). Include the screenshots and a link to the spec. Follow the review rounds of AGENTS.md and the memory rule: ship after the first round with no Medium or higher finding open.
- [ ] **Step 4:** After the merge, watch Images and the Production check until the new image serves `qedsquare.com`. Then check the live pages by hand: `/explore?q=total`, `/about` (press `/`), and `/`.
