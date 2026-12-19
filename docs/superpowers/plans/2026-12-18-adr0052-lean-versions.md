# ADR 0052 Implementation Plan: Lean versions by demand, re-checks by evidence

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement ADR 0052 in phases that each ship to production on their own: show every Lean
toolchain and its demand, hold requests on toolchains QED does not serve yet, serve the toolchains
people pin, record kernel defects, and re-check only what a defect touches.

**Architecture:** Demand and toolchain state are read models over Postgres (`qed-core::read`),
served by the site, the API and MCP (`qed-web`). The worker holds and resumes candidates by
toolchain. New toolchains enter through the verify image (`deploy/verify`) and environment files.
Defects, relisting, successor environments and re-checks are worker jobs over stored kernel
results, judged by the existing `listing.rs` rule.

**Tech Stack:** Rust (axum, sqlx, askama, rmcp), Postgres migrations, Docker (verify image),
Playwright and axe-core browser checks, GitHub Actions merge train.

**Spec:** `docs/decisions/0052-lean-versions-and-rechecks.md` (PR #296). Research for this plan:
issue #258, issue #298.

## Global Constraints

- Every count on the site comes from a query. No hard-coded toolchain or kernel lists in pages.
- Read layer: keyset paging only; a test fails on `offset` (`crates/qed-core/src/read/mod.rs`).
- Errors reach people and agents as `{"error":{"code","message","next"}}`.
- Every public page: canonical URL, a title that names the thing, a meta description of at least 40
  characters, JSON-LD, one `h1`, no inline style (`tests/common/mod.rs` `check_head`).
- Page weight under 50 kB with brotli and server time under 1,500 ms (`tests/site.rs`).
- WCAG 2.2 AA at 390 and 1280 px, light and dark, keyboard only (`tests/e2e/check_site.py`).
- Writing rules of AGENTS.md: no em-dash asides, no banned words, plain declarative sentences.
- Migrations are additive. Use numbers 0442 and up for this work (main has 0441; other branches use 0429 to 0430).
- No verdict or attestation is ever edited. Status changes go through `listing.rs` only.
- Each phase is one or more pull requests through `scripts/ship.sh`, reviewed by a fresh agent
  (at most three rounds), and verified live on qedsquare.com before the next phase ships.

## Review Focus

- A toolchain string that is not a release or release candidate (`nightly-2026-11-01`, a fork such
  as `myorg/lean4:custom`, whitespace, a trailing newline from a `lean-toolchain` file): normalized
  by trimming, refused as `unsupported` with a reason, never shown as wanted.
- A toolchain with zero listed declarations and zero demand that is served (v4.36.0 today): shown
  as `serving` with zeros, not hidden.
- The same account requesting the same toolchain many times: counts once toward "wanted".
- A held request whose toolchain becomes served while the worker is down: resumed at the next start.
- A page or API reader on a slow connection: `/toolchains` stays under the page budget with 50
  toolchains.

---

## Phase 1: Toolchains are visible and demand is counted

One pull request, branch `feat/toolchains-page`. No change to verdicts or the worker's run path.

### Task 1: Record toolchain demand

**Files:**
- Create: `migrations/0442_toolchain_demand.sql` and `migrations/0443_toolchain_stats.sql`
- Create: `crates/qed-core/src/db/toolchains.rs` (register in `crates/qed-core/src/db/mod.rs`)
- Modify: `crates/qed-core/src/db/native.rs` (the `UnsupportedToolchain` branch of `enqueue`)
- Modify: `crates/qed-core/src/db/verification_batches.rs` (the toolchain mismatch branch)
- Test: in `crates/qed-core/src/db/toolchains.rs` (`#[cfg(test)]`, `crate::db::testdb::pool()`)

**Interfaces:**
- Produces: table `toolchain_demand(toolchain text, account_id uuid null, via text, at timestamptz)`,
  unique on `(toolchain, account_id, via)` with `at` refreshed on conflict; index on `(toolchain, at)`.
- Produces: `pub enum ToolchainKind { Release, Candidate, Unsupported(&'static str) }` and
  `pub fn classify(toolchain: &str) -> (String, ToolchainKind)` returning the trimmed string.
  `leanprover/lean4:vX.Y.Z` is `Release`, `leanprover/lean4:vX.Y.Z-rcN` is `Candidate`, anything
  else is `Unsupported("nightly toolchains are not served")` or
  `Unsupported("only leanprover/lean4 releases are served")`.
- Produces: `pub async fn record_demand(ex, toolchain: &str, account: Option<Uuid>, via: &str) -> sqlx::Result<()>`.
  `via` is one of `native`, `batch`, `learn`.

- [ ] **Step 1:** Write failing tests `classify_accepts_releases_and_candidates`,
  `classify_refuses_nightlies_and_forks` (cases from Review Focus), and
  `demand_counts_an_account_once` (record twice, one row; `at` moves forward).
- [ ] **Step 2:** Run `cargo test -p qed-core toolchains` and see them fail.
- [ ] **Step 3:** Write the migration and the module.
- [ ] **Step 4:** In `native::enqueue`, call `record_demand(&mut *tx, toolchain, Some(owner.id), "native")`
  and commit before returning `UnsupportedToolchain`. In verification batches, record with
  `via = "batch"` for a source revision whose toolchain no environment serves.
- [ ] **Step 5:** Run the tests and `cargo clippy -p qed-core --all-targets -- -D warnings`. Commit
  `feat(core): record demand for Lean toolchains`.

### Task 2: Toolchain read model

**Files:**
- Create: `crates/qed-core/src/read/toolchains.rs` (register in `read/mod.rs`)
- Test: same file

**Interfaces:**
- Consumes: `environments` (`toolchain`, `kernels`, `kernel_profile`), `toolchain_demand`,
  `theorems`/`verifications`/`builds` joins of `read/theorems.rs:417-423`.
- Produces:
  ```rust
  pub struct Kernel { pub name: String, pub version: String, pub family: Option<String>, pub counts: bool, pub own: bool }
  pub struct Toolchain {
      pub toolchain: String,          // "leanprover/lean4:v4.36.0"
      pub version: String,            // "v4.36.0"
      pub state: State,               // Serving | Onboarding | Dormant | Unsupported
      pub reason: Option<String>,     // for Unsupported, from classify
      pub kernel_profile: Option<String>,
      pub kernels: Vec<Kernel>,       // from the newest environment row of the toolchain; never argv or paths
      pub accounts_asking: i64,       // distinct accounts in toolchain_demand, last 180 days
      pub listed: i64,                // public verified + conditional theorems
      pub last_run: Option<DateTime<Utc>>,
  }
  pub async fn list(pool: &PgPool) -> sqlx::Result<Vec<Toolchain>>
  ```
  `state`: `Serving` when an environment row has the toolchain and a run or demand within 180 days
  (or the row is newer than 180 days); `Dormant` when served but neither; `Onboarding` when not
  served, a release or candidate, and wanted (decision 2: at least 3 accounts in 180 days);
  toolchains with 1 or 2 accounts are listed as `Requested` with `accounts_needed = 3 - n`.
  Add `Requested` to `State` and `pub accounts_needed: i64` to `Toolchain`.
  Sort: serving by version descending, then onboarding and requested by accounts descending.
  Version order compares the numeric parts, release after its candidates.

- [ ] **Step 1:** Failing tests: `served_toolchain_lists_counted_and_advisory_kernels`
  (insert an environment row with the kernels JSON of `deploy/verify/environments/env-v4.33.1-core.json`,
  expect two counted kernels and `own` on `lean-4.33.1`, no `argv` in the output),
  `three_accounts_make_a_toolchain_wanted`, `two_accounts_need_one_more`,
  `sorts_by_version_not_text` (`v4.9.0` before `v4.10.0`, `v4.37.0-rc1` before `v4.37.0`).
- [ ] **Step 2:** Run, see them fail. **Step 3:** Implement. **Step 4:** Run, pass, clippy.
- [ ] **Step 5:** Commit `feat(core): read Lean toolchains with state and demand`.

### Task 3: `/toolchains` page

**Files:**
- Create: `crates/qed-web/src/pages/toolchains.rs`, `web/templates/toolchains.html`
- Modify: `crates/qed-web/src/lib.rs` (route before `/{page}`), `crates/qed-web/src/pages/mod.rs`,
  `crates/qed-core/src/names.rs` (`RESERVED`, sorted), `crates/qed-web/src/seo.rs` (sitemap list
  and `llms.txt`), `web/templates/parts/document_footer.html` (link "Lean versions"),
  `crates/qed-web/src/seed.rs` (seed kernels with `counts`, `family`, `own`, and `kernel_profile`)
- Test: `crates/qed-web/tests/toolchains.rs`; add `/toolchains` to the budget loop in
  `tests/site.rs` and to the indexable set; add it to `tests/e2e/check_site.py` page lists.

**Content (exact copy):**
- Title: `Lean versions QED checks`. `h1`: `Lean versions`.
- Lead: `QED checks a proof with the kernels of the Lean release it pins. Each release has its own
  kernels, and a release that people pin is added. This page lists every release QED checks or has
  been asked to check.` followed by the end mark the layout gives lead paragraphs.
- Meta description: `The Lean 4 releases QED verifies proofs on, the kernels that decide each
  verdict, and the releases people have asked for.`
- One table per state with a caption: `Checked`, `Being added`, `Asked for`, `Not checked`.
  Columns for Checked: Release, Kernels that decide, Advisory kernels, Listed theorems, Last run.
  Kernels render with the kernel strip squares the theorem page uses (filled square per counted
  kernel), names as text beside them, never colour alone.
  Asked for: Release, Accounts asking, "N more needed".
- Empty states: `No release is being added now.` and `No other release has been asked for.`
- JSON-LD: `WebPage` with `about` = `SoftwareApplication` named `Lean 4`, and an `ItemList` of the
  served releases.
- A closing paragraph: `To ask for a release, push a proof that pins it. Each account counts once.`
  linking `/connect`.

- [ ] **Step 1:** Failing test `toolchains_page_lists_served_releases_and_kernels` (seeded app:
  `check_head("/toolchains", .., true)`, the seeded v4.36.0 row shows six counted kernel names,
  the v4.33.1 row shows `lean-4.33.1` as deciding and `nanoda-4.36` as advisory) and
  `toolchains_page_shows_requested_release_and_accounts_needed`.
- [ ] **Step 2:** Run `cargo test -p qed-web --test toolchains`, fail. **Step 3:** Implement.
- [ ] **Step 4:** Run the web tests: `cargo test -p qed-web` (needs `DATABASE_URL`, `scripts/dev-db.sh`).
- [ ] **Step 5:** Run `scripts/dev.sh` and check `/toolchains` at 390 and 1280 px, light and dark,
  keyboard only, with `crates/qed-web/tests/e2e/check_site.py`.
- [ ] **Step 6:** Commit `feat(web): list Lean versions and their kernels`.

### Task 4: API and MCP

**Files:**
- Modify: `crates/qed-web/src/api.rs` (handler `list_toolchains`, `pub async fn toolchains_json`),
  `crates/qed-web/src/lib.rs` (route `/api/v1/toolchains`), `crates/qed-web/src/responses.rs`
  (`ToolchainList`, `ToolchainItem`, `KernelItem` with JsonSchema), `crates/qed-web/src/openapi.rs`
  (`PATHS` and `document()`), `crates/qed-web/src/mcp.rs` (tool `list_toolchains`, `NoArgs`,
  read-only, title `List Lean versions`), `docs/api.md`, `docs/mcp.md`, `skill/qed/SKILL.md`,
  `crates/qed-web/src/pages/docs.rs` if `/connect` needs the line.
- Test: `tests/openapi.rs` (call the path and the tool; strict schema), `tests/site.rs` checks pass.

**Interfaces:**
- Response: `{"toolchains":[{"toolchain","version","state","reason","kernel_profile","kernels":[{"name","version","family","counts","own"}],"accounts_asking","accounts_needed","listed","last_run"}],"wanted_at_accounts":3,"window_days":180}`.
  `state` is one of `serving`, `onboarding`, `requested`, `dormant`, `unsupported`.

- [ ] **Step 1:** Add the path and tool calls to `tests/openapi.rs`; run, fail.
- [ ] **Step 2:** Implement; run `cargo test -p qed-web --test openapi --test site`; pass.
- [ ] **Step 3:** Commit `feat(web): toolchains in the API and over MCP`.

### Task 5: Errors that say what to do

**Files:**
- Modify: `crates/qed-web/src/native.rs:81-86`, `crates/qed-web/src/pages/learn.rs:947-955`,
  `crates/qed-worker/src/verify.rs:250-272` message text.
- Test: existing tests of these errors, updated.

Copy: message `QED does not check Lean {version} yet. QED recorded your request.`;
next `See {origin}/toolchains for the releases QED checks. A release is wanted when 3 accounts at least 7 days old ask for it within 180 days.`
The worker's skip reason keeps naming the releases it has and adds the same `/toolchains` link.

- [ ] Steps: failing test on the new copy, implement, pass, commit `feat(web): say how to get a Lean release added`.

### Task 6: Ship Phase 1

- [ ] Run `cargo fmt --all --check && cargo clippy --all-targets -- -D warnings && cargo test --all`
  and `cargo deny check`. Grep the diff for the banned words of AGENTS.md.
- [ ] Fresh reviewer (at most three rounds). Fix Medium and higher.
- [ ] `scripts/ship.sh feat/toolchains-page --body-file <body>`; wait for the merge.
- [ ] Verify live: `/api/v1/version` commit equals the merge; `curl https://qedsquare.com/toolchains`
  returns 200 with both served releases; `GET /api/v1/toolchains` validates; MCP `list_toolchains`
  answers; run `tests/e2e/check_site.py --production` for `/toolchains`.

---

## Phase 2: Serve Lean v4.35.0, v4.37.1 and v4.34.1

Branch `feat/lean-v4.35-v4.37`, then `feat/lean-v4.34`. Touches the trust boundary: second reviewer.

Findings (issue #258 research, 18 Dec): v4.35.0 and later ship the six kernels, `leanexport` and
`lake comparator` themselves; v4.35.0's `LeanChecker.lean` and `Lake/CLI/Check.lean` equal
v4.36.0's. v4.34.1 ships none of them and needs the v4.33.1 recipe (lean4export `076e8e5`,
lean4lean `0985461`, a rebased `leanchecker.patch`). Release SHA-256: v4.34.1
`47bf4bbd78f70c2e9670598ab7124d92b6efb7330ff33e5fbb4030f6fd72e4e4`, v4.35.0
`7289597a44543246c9227b8cae501767e095ce17f6d448b95fc4a8dc97268f6d`; measure v4.37.1's when pinned.

### Task 7: Six-kernel profiles for v4.35.0 and v4.37.1

**Files:**
- Modify: `deploy/verify/Dockerfile` (tarball pins and loop; one `COPY` layer per toolchain),
  `deploy/lean/build.sh` (bundled `LeanExport` from minor 35), `deploy/verify/keyed-binaries.sha256`
- Create: `deploy/verify/environments/env-v4.35.0-core.json`, `env-v4.37.1-core.json`, each a copy
  of `env-v4.36.0-core.json` with paths and versions of its own release, profile `v4.35-six` and
  `v4.37-six`
- Modify: `crates/qed-verify/src/env.rs:886` (count of environments), `scripts/smoke-image.sh`
  (one core pair per new environment), `scripts/tests/test_smoke_image.py`, `scripts/tests/mutate.py`
- Create: a CI job `attacks (<env>)` in `.github/workflows/ci.yaml` that runs
  `QED_TEST_ENV=/opt/qed/environments/env-<id>.json cargo test -p qed-verify --test attacks -- --test-threads=1`
  inside the built verify image for each environment whose files changed
- Modify: `docs/verification.md` ("Kernels per toolchain": one section per profile with the
  measured `Init` timings), `docs/operations.md` (the checklist for the next release),
  `crates/qed-web/src/pages/docs.rs:158` and `web/templates/about.html` (kernel copy becomes a link
  to `/toolchains` instead of naming releases)

- [ ] Steps: build in CI (macOS cannot run the linux toolchains), read the measured kernel times on
  each `Init` export from the smoke logs, require all six kernels and the comparator to accept the
  good pair and the attack corpus to pass, record image size before and after, then ship and verify
  that `/toolchains` lists the new releases as `serving` with six deciding kernels.

### Task 8: v4.34.1 with replay kernels

Recipe of v4.33.1 at lean4lean `0985461`, lean4export `076e8e5`, and
`deploy/lean/replay/leanchecker-v4.34.patch` (hunk 2 uses `discard <| env.toKernelEnv.replay
newConstants`). Profile `v4.34-fresh+v4.36-advisory`. Check the reference table without partial
constants (lean4export `0c79a8b` omits them) before the core check relies on it.

---

## Phase 3: Hold requests until their Lean release is served

Branch `feat/pending-toolchain`. Candidate state `pending_toolchain` (migration 0444 widens
`candidates_state_check` and adds `candidates.toolchain text` with a partial index on
`state = 'pending_toolchain'`). `native::enqueue` stores a held candidate instead of returning
`UnsupportedToolchain` for releases and candidates; nightlies and forks keep the 422 with the
`classify` reason. The worker, at start and after each environment upsert, queues held candidates
whose toolchain it now serves (idempotency key `verify:<id>:toolchain`). The draft, run and API
status show `Waiting for Lean vX: N more accounts needed` or `Waiting for Lean vX: being added`.
Tests: hold, resume on start, no resume for an unserved toolchain, nightly refused.
Amend ADR 0052 decision 2 in the same pull request: every request on a release or candidate is
held and counts as demand; not-wanted toolchains are held too.

## Phase 4: Defect records and relisting

Branch `feat/defects`. Migration 0445: `run_kernels(verification_id, kernel_name, binary_sha256,
kernel_build, counts, family, own)` filled for new runs by the worker and backfilled from
attestations; `defects` (append-only, columns of ADR 0052 decision 5, `supersedes`); `theorems`
status `rechecking` in `theorems_status_check`; `relist` job kind. `relist` reuses
`listing.rs::judge` on stored kernel results minus the affected builds and writes `theorems.status`
with the defect id. Defect records come from `deploy/defects/*.json`, loaded at worker start and
appended to the log. First record: issue #298. Pages, API and MCP show defects on theorem records.

## Phase 5: Successor chains and re-checks

Branch `feat/rechecks`. `succeeds` and `reason` in environment files; take-back for runs in a later
link; no environment sweep for successors (`sweep.rs`); `recheck` job kind ordered by effect, DOI,
dependents and reads; `QED_RECHECK_CPU_HOURS`; `/toolchains` shows open defects with counts. Then
the v4.33.1 lean4lean bump of #298 ships as the first successor.

## Phase 6: Strengthen pass, kernel-only path, weighted sample, closure-hash rule, onboarding pipeline

Each its own branch after a storage measurement of kept exports (ADR 0052 decision 7). Detailed
plans are written when Phase 5 is live.
