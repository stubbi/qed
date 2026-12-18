# Signed-in home and profiles Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship the signed-in home at `/` and richer profiles at `/{handle}` to qedsquare.com.

**Architecture:** Server-rendered askama pages in `qed-web` over new read functions in `qed-core`.
Profile fields are new columns on `identities`; avatars are a new `avatars` table of PNG bytes;
follows gain an identity id. Feed events are derived by queries over `theorems`, `verifications`
and `follows`. The API and MCP expose the same data.

**Tech Stack:** Rust stable, axum, askama, sqlx (Postgres), `png` + `zune-jpeg` + `tiny-skia`
(already in `Cargo.lock` via `resvg`), one stylesheet `web/static/site.css`.

**Spec:** `docs/superpowers/specs/2026-12-18-home-and-profile-design.md`

## Global Constraints

- AGENTS.md applies in full: writing rules (no em dashes, no listed words; grep before done), WCAG 2.2
  AA at 390 and 1280 px in light and dark with keyboard only, no `unwrap`/`expect` outside tests.
- Every commit passes `cargo fmt --all --check && cargo clippy --all-targets -- -D warnings`,
  `cargo test --all` (with `DATABASE_URL`; `scripts/dev-db.sh`), `cargo deny check`.
- Migrations are additive. Each gets an entry in `docs/schema-changes.md`. A table or column the
  site writes gets its grant in the migration and in `WEB_WRITES` / `WEB_UPDATES_COLUMNS` in
  `crates/qed-core/src/db/roles.rs`.
- Pages work without JavaScript. Tabs are links with their own URLs.
- Every count comes from a query. No estimates.
- Home and profile HTML each at most 48 KB uncompressed (`49_152` bytes).
- Only external fetch added: `https://avatars.githubusercontent.com/u/{github_id}?s=460`, 10 s
  timeout, at most 2 MB read, never inside a page request.
- Review: at most three rounds per PR, merge after the first round with no Medium or higher open.
- Commit subjects: imperative, under 72 characters, scoped. End with
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. A handle equal to a reserved word, or a GitHub owner whose login is reserved (`learn`, `press`):
   the page stays at `/@{login}`, `/{login}` shows the site page. Pinned in Task 1.
2. A hostile avatar upload (PNG declaring 60000×60000, truncated JPEG, a GIF, 3 MB): refused with
   a message, process memory stays bounded. Pinned in Task 3.
3. A follow survives a rename of the followed account, and does not move to a new account that
   takes the old name. Pinned in Task 2.
4. A signed-in account with no claims, no projects and no follows: home shows New across QED, the
   left column says how to verify a repository, nothing is blank. Pinned in Task 7.
5. Biography or website containing `<script>`, `javascript:` or a newline flood: stored as text,
   rendered escaped, website refused unless `https://`. Pinned in Task 2.

---

## PR layout

| PR | Tasks | Branch |
| --- | --- | --- |
| 1 | 1 | `feat/handle-root-urls` |
| 2 | 2, 3, 4 | `feat/profile-fields` |
| 3 | 6, 5 | `feat/profile-page` |
| 4 | 7 | `feat/signed-in-home` |
| 5 | 8, 9 | `feat/profile-feed-api` |
| – | 10 | verification on qedsquare.com |

Each PR is cut from the previous one once that has merged (or stacked while it is in the merge
train), shipped with `scripts/ship.sh <branch>`.

---

### Task 1: Profiles at `/{handle}` and reserved names

**Files:**
- Create: `crates/qed-core/src/names.rs` (export from `lib.rs`)
- Create: `docs/decisions/0051-handles-at-the-root.md`
- Modify: `crates/qed-web/src/lib.rs` (`root_file`, router), `crates/qed-core/src/read/owners.rs`
  (`of`, new `page`), `crates/qed-core/src/db/signin.rs` (`Error`, `handle_free`),
  `crates/qed-web/src/auth.rs`, `auth_passkey.rs`, `api.rs`, `pages/feed.rs`,
  `pages/feed/return_path.rs`, `pages/profile.rs`, `seo.rs` (sitemap), every template with `/@`
  (`profile.html`, `feed.html`, `auth.html`, `settings.html`, `native_release.html`,
  `certificate.html`, `discussion.html`, `proof_graph.html`), `web/static/*.js` if any builds `/@`
- Test: `crates/qed-web/tests/profile.rs`, `crates/qed-web/tests/site.rs`

**Interfaces:**
- Produces: `qed_core::names::RESERVED: &[&str]`, `qed_core::names::is_reserved(name: &str) -> bool`
  (case-insensitive), `qed_core::read::owners::page(login: &str) -> String` returning `/{lower}` or
  `/@{lower}` when reserved. Every link to a profile goes through `owners::page`.
- `signin::Error::NameReserved` with the message "That name is reserved for a QED page. Choose another handle."

- [ ] **Step 1: Write failing tests** in `tests/site.rs`:
  `every_top_level_route_is_reserved`: parse `include_str!("../src/lib.rs")` like the API-path test
  at `site.rs:352`, collect the first segment of every `.route("/…")` in the page router plus
  `api`, `internal`, `metrics`, `healthz`, `static`, `.well-known`; assert each is
  `names::is_reserved`. Also assert `RESERVED` contains `settings admin api new login signup docs blog
  help support security terms privacy home`.
  In `tests/profile.rs`:
  `profiles_live_at_the_root`: `/leanprover-community` → 200 with canonical
  `https://qedsquare.com/leanprover-community`; `/@leanprover-community` → 308 `Location:
  /leanprover-community`; `/LeanProver-Community` → 308 to lower case; `/no-such-owner` → 404.
  `reserved_logins_keep_the_at_page`: seed a project with `repo_url
  https://github.com/learn/x` and a verified theorem; `/@learn` → 200 with canonical `/@learn`;
  `/learn` → the course index (unchanged).
  `sign_up_refuses_a_reserved_handle`: POST `/auth/new` with handle `explore` → 422 and body
  contains "reserved for a QED page".
- [ ] **Step 2: Run** `cargo test -p qed-web --test profile --test site` — expect FAIL.
- [ ] **Step 3: Implement.** `root_file` serves a valid, non-reserved `page` as a profile; `@x`
  redirects 308 to `owners::page(x)` unless reserved, in which case it serves the profile. Profile
  canonical, JSON-LD `url`, sitemap entries and `owners::of` use `owners::page`. Update the test at
  `owners.rs:96`. `signin::handle_free` returns `NameReserved` first. Replace every `/@` link listed
  above. Write ADR 0051 (status accepted, 18 Dec 2026): handles move to `/{name}`, the reserved list,
  reserved logins and existing reserved handles keep `/@`, amends ADR 0013.
- [ ] **Step 4: Run** `cargo test --all` — expect PASS; `rg -n '"/@|/@\{' crates web` shows only
  `owners::page` and the redirect.
- [ ] **Step 5: Commit** `feat(web): serve profiles at /{handle}`.

### Task 2: Profile fields, pins and follows by identity

**Files:**
- Create: `migrations/0424_native_profiles.sql`, `crates/qed-core/src/db/profiles.rs`
- Modify: `crates/qed-core/src/db/mod.rs`, `crates/qed-core/src/db/follows.rs`,
  `crates/qed-core/src/db/signin.rs` (`claim`, `rename`), `crates/qed-core/src/db/roles.rs`,
  `docs/schema-changes.md`
- Test: `crates/qed-core/src/db/profiles.rs` (unit), `crates/qed-web/tests/follows.rs`

**Interfaces:**
- Migration: `alter table identities add column biography text not null default '' check
  (length(biography) <= 160), add column affiliation text not null default '' check (length <= 100),
  add column location text not null default '' check (length <= 60), add column website text check
  (website ~ '^https://' and length(website) <= 200), add column orcid text check (orcid ~
  '^\d{4}-\d{4}-\d{4}-\d{3}[\dX]$'), add column pinned uuid[] not null default '{}' check
  (cardinality(pinned) <= 6)`. `create table avatars (id uuid primary key default
  gen_random_uuid(), identity_id uuid unique references identities(id), github_id text unique,
  source text not null check (source in ('upload','github')), large bytea not null check
  (length(large) <= 524288), small bytea not null check (length(small) <= 131072), sha256 text not
  null, stored_at timestamptz not null default now(), check (num_nonnulls(identity_id, github_id) =
  1))`. `alter table follows add column identity_id uuid references identities(id)` plus index
  `follows_identity (identity_id)`; backfill from `identities.handle = 'qed:'||handle` and
  `owner_claims.login = handle`. Grants: `insert, update, delete on avatars`, `update (identity_id)
  on follows` to `qed_web_access`.
- Produces in `db/profiles.rs`:
  `pub struct ProfileInput { pub biography: String, pub affiliation: String, pub location: String,
  pub website: String, pub orcid: String }` (`Deserialize`, `JsonSchema`);
  `pub struct Fields { pub biography: String, pub affiliation: String, pub location: String, pub
  website: Option<String>, pub orcid: Option<String>, pub pinned: Vec<Uuid> }`;
  `pub enum FieldError { TooLong(&'static str, usize), Website, Orcid, Pin }` with `Display`
  messages naming the field and the fix;
  `pub fn validate(input: &ProfileInput) -> Result<Fields, FieldError>` (trims, strips control
  characters except none, empty → `None`/empty);
  `pub fn orcid_valid(id: &str) -> bool` (ISO 7064 MOD 11-2);
  `pub async fn fields(pool, identity: Uuid) -> sqlx::Result<Fields>`;
  `pub async fn save(pool, identity: Uuid, f: &Fields) -> sqlx::Result<()>`;
  `pub async fn set_pins(pool, identity: Uuid, ids: &[Uuid]) -> Result<(), FieldError>` (refuses ids
  not owned through `owner_claims` / native projects, more than 6).
- `follows::follow` stores `identity_id` when the handle resolves to an account or claimed owner;
  `following`, `followers` and `feed` match on `identity_id` when set, else on `handle`.
  `signin::claim` fills `identity_id` for follows of the newly claimed login.
  `pub async fn follows::followers_of(pool, identity: Option<Uuid>, handle: &str) -> sqlx::Result<i64>`;
  `pub async fn follows::following_count(pool, follower: Uuid) -> sqlx::Result<i64>`.

- [ ] **Step 1: Write failing unit tests**: `orcid_valid("0000-0002-1825-0097")` true,
  `orcid_valid("0000-0002-1825-0098")` false; `validate` refuses 161-char biography with
  `TooLong("Biography", 160)`, refuses `http://x.org` and `javascript:alert(1)` as `Website`, keeps
  `<script>` in a biography as literal text.
- [ ] **Step 2: Write failing DB test** `a_follow_follows_the_person` in `tests/follows.rs`: A
  follows `qed:alice`; alice renames to `alice2` (`signin::rename`); a new account takes `alice`;
  A's following list has `alice2`, not the new `alice`, and the new account's follower count is 0.
- [ ] **Step 3: Run** `cargo test -p qed-core profiles && cargo test -p qed-web --test follows` — FAIL.
- [ ] **Step 4: Implement** migration, module, follows changes, roles arrays (bump lengths),
  schema-changes entry.
- [ ] **Step 5: Run** `cargo test --all` including `every_relation_has_the_privileges_of_its_kind` — PASS.
- [ ] **Step 6: Commit** `feat(core): store profile fields and follow identities`.

### Task 3: Avatars

**Files:**
- Create: `crates/qed-web/src/avatar.rs`, `crates/qed-core/src/db/avatars.rs`
- Modify: `crates/qed-web/Cargo.toml` (direct deps `png`, `zune-jpeg`, `tiny-skia` at the
  versions in `Cargo.lock`; axum feature `multipart`), `crates/qed-web/src/identity.rs`
  (`GitHubUser` gains `id` use for avatar), `crates/qed-web/src/auth.rs` (queue fetch after GitHub
  sign-in), `crates/qed-web/src/lib.rs` (route), `crates/qed-web/src/state.rs` (fetch due map)
- Test: unit tests in `avatar.rs`, `crates/qed-web/tests/avatars.rs`, fixtures in
  `crates/qed-web/tests/fixtures/avatars/`

**Interfaces:**
- `pub struct Normalised { pub large: Vec<u8>, pub small: Vec<u8>, pub sha256: String }`
- `pub enum AvatarError { TooLarge, Format, Dimensions, Decode }` with messages: "The image is
  larger than 2 MB.", "Upload a PNG or JPEG image.", "The image is larger than 6000 by 6000
  pixels.", "The image could not be read."
- `pub fn normalise(bytes: &[u8]) -> Result<Normalised, AvatarError>`: sniff magic bytes; read
  the header and refuse width or height > 6000 before decoding; decode; centre-crop square; resize
  to 460 and 96 with `tiny-skia` bicubic; encode PNG without ancillary chunks.
- `db::avatars::{put(pool, owner: AvatarOwner, source, &Normalised), get(pool, owner, size: Size)
  -> Option<(Vec<u8>, String)>, stored_at(pool, owner) -> Option<DateTime<Utc>>, remove(pool,
  identity)}`, `pub enum AvatarOwner { Identity(Uuid), GitHub(String) }`, `pub enum Size { Large, Small }`.
- `pub fn avatar::refresh_github(st: Shared, owner: AvatarOwner, github_id: String)`: spawns a
  tokio task, at most once a week per owner (map in `AppState`), GET the URL in Global
  Constraints, `normalise`, `put` with source `github`. Never replaces an `upload`.
- Route `GET /{handle}/avatar/{sha}.png` and `/{handle}/avatar/{sha}-96.png`:
  `Cache-Control: public, max-age=31536000, immutable`, 404 when the sha is not current. Helper
  `pub async fn avatar::url(st, owner) -> Option<String>`.

- [ ] **Step 1: Write failing unit tests**: a 1×1 PNG → large is 460×460 PNG and small 96×96; a
  JPEG with EXIF → output has no `eXIf`/`tEXt` chunk; a PNG header declaring 60000×60000 →
  `Dimensions` without allocating (assert returns within 50 ms); truncated JPEG → `Decode`; GIF
  bytes → `Format`; 2 MB + 1 → `TooLarge`.
- [ ] **Step 2: Write failing DB test** `avatars_are_served_immutable`: `put` for an identity,
  GET the URL from `avatar::url` → 200 `image/png`, immutable cache header; a stale sha → 404.
- [ ] **Step 3: Run** — FAIL. **Step 4: Implement.** **Step 5: Run** `cargo test --all` and
  `cargo deny check` — PASS.
- [ ] **Step 6: Commit** `feat(web): store and serve avatars`.

### Task 4: Profile settings

**Files:**
- Modify: `crates/qed-web/src/pages/settings.rs`, `web/templates/settings.html`,
  `crates/qed-web/src/lib.rs`, `web/static/site.css`
- Test: `crates/qed-web/tests/settings.rs`

**Interfaces:**
- Routes: `POST /settings/profile` (form `ProfileInput`), `POST /settings/avatar` (multipart field
  `avatar`, body limit 2 MB + 64 KB), `POST /settings/avatar/remove`, `GET /settings/pins`,
  `POST /settings/pins` (form field `pin` repeated, up to 6).
- Notices: `done=profile` "Profile saved.", `done=avatar` "Picture saved.", `done=pins` "Pinned
  results saved."
- The profile section of `settings.html` gains labelled inputs Biography (textarea, `maxlength=160`
  with a live count only as progressive enhancement), Affiliation, Location, Website, ORCID iD; the
  avatar with Upload and Remove; a link "Choose pinned results". Errors render in the existing
  `au-error` with `role="alert"` and the field gets `aria-invalid` and `aria-describedby`.
- `/settings/pins` lists the account's verified results by use, 50 per page, checkboxes, a
  counter "{n} of 6 chosen".

- [ ] **Step 1: Write failing tests**: save all five fields → `/settings?done=profile`, then the
  profile JSON (`signin::profile` + `profiles::fields`) has them; website `http://x` → 422 with
  "Website must start with https://"; upload `tests/fixtures/avatars/square.png` → 303 and
  `avatars` row with source `upload`; POST without origin header → redirect to `/auth` (existing
  `verify_origin`); 7 pins → 422.
- [ ] **Step 2–4:** run (FAIL), implement, run `cargo test --all` (PASS).
- [ ] **Step 5: Commit** `feat(web): edit profile, picture and pins in settings`.

### Task 5: The profile page

**Files:**
- Modify: `crates/qed-web/src/pages/profile.rs` (split into `pages/profile/{mod,overview,tabs,cite}.rs`
  if it passes ~400 lines), `web/templates/profile.html` (overview), create
  `web/templates/profile_list.html` (Results, Projects, Certificates, Followers, Following share
  it), `web/templates/parts/profile_side.html`, `web/static/site.css` (`pf-*` section),
  `crates/qed-core/src/read/owners.rs`
- Test: `crates/qed-web/tests/profile.rs`

**Interfaces:**
- Routes (under the profile dispatch): `/{handle}` Overview, `/{handle}/results`,
  `/{handle}/projects`, `/{handle}/certificates`, `/{handle}/followers`, `/{handle}/following`,
  `/{handle}/cite.bib`, `/{handle}/cite.json`, `/{handle}/feed.xml`. Same under `/@{login}` for
  reserved logins.
- `pub async fn owners::summary(pool, logins: &[String], native_owner: Option<Uuid>) ->
  sqlx::Result<Summary { verified: i64, conditional: i64, uses: i64, last_checked: Option<DateTime<Utc>> }>`
  reading `web_project_stats` and `web_usage_stats` (no count over `theorems` per request).
- `pub async fn owners::activity(pool, logins, native_owner) -> sqlx::Result<Vec<(NaiveDate, i64)>>`:
  results first verified per day, from the first such day, at most 365 days. Uses an index on
  `theorems (project_id, first_verified_at)`; add it in Task 2's migration if absent, with a plan
  test in `site.rs:482`.
- Consumes Task 6: `read::feed::events(pool, Scope::You(id), None, 5)` for Recent activity
  (accounts only; an unclaimed owner shows no Recent activity). Task 6 runs before this task.
- Activity grid: one `<i>` per day, `border-radius: 50%`, four levels by quartile of the account's
  own non-zero days, `role="img"` with label "{n} results first verified on {d} days since {date}".
  Hidden below 640 px.
- Pinned: `fields.pinned`, else the six most used results labelled "Most used" instead of "Pinned".
- Side column copy: unclaimed shows "Not claimed yet" and "Sign in with GitHub to claim it" linking
  `/auth`. Owner sees "Edit profile" → `/settings#profile`; others the existing follow form.
- Cite: BibTeX `@misc{qed-{handle}, author = {{display name}}, title = {Verified Lean results of
  {display name}}, publisher = {QED}, url = {canonical}, note = {Accessed {date}}}` and CSL-JSON
  type `dataset`.
- JSON-LD: `ProfilePage` with `mainEntity` `Person` (or `Organization` for kind organisation),
  `image` the avatar URL, `sameAs` GitHub, ORCID and website. `noindex` unless the summary has
  `verified > 0`.

- [ ] **Step 1: Write failing tests**: an account with fields, an avatar, two claimed repos and
  follows renders name, handle, biography, every fact, follower and following counts that equal the
  DB, `<img` with the avatar URL and `alt=""` beside the visible name, four stat numbers equal to
  `owners::summary`, the grid's cell count equals days since first result (≤ 365); tab links with
  `aria-current="page"` on the active one; `/stubbi/results?after=` pages by 20; unclaimed owner
  page has "Not claimed yet" and no "Edit profile"; `cite.bib` parses as one entry; profile with 0
  verified has `noindex`; `p.bytes < 49_152`; HTML contains no `src="http` (no external images).
- [ ] **Step 2: Run** — FAIL. **Step 3: Implement** to the mockup layout in the spec (side column
  296 px, 240 px avatar; stacked at < 768 px with 96 px avatar). **Step 4: Run** `cargo test --all`
  — PASS.
- [ ] **Step 5: Browser check** with `scripts/dev.sh` and the e2e script (Task 9 adds the pages):
  390 and 1280, light and dark, keyboard only. Save screenshots for the PR.
- [ ] **Step 6: Commit** `feat(web): profile overview, tabs and citation`.

### Task 6: Feed events

**Files:**
- Create: `crates/qed-core/src/read/feed.rs`
- Modify: `crates/qed-core/src/read/mod.rs`, `crates/qed-core/src/db/follows.rs` (move the
  `logins` CTE into a shared fn), `crates/qed-web/tests/site.rs` (query plans)
- Test: `crates/qed-web/tests/follows.rs`

**Interfaces:**
- `pub enum Scope { Following(Uuid), All, You(Uuid) }`
- `pub enum Event { Verified { owner: String, project: String, repo_url: Option<String>, run_day:
  NaiveDate, count: i64, first: Vec<TheoremRow>, at: DateTime<Utc> }, CheckedAgain { owner:
  String, project: String, toolchain: Option<String>, still: i64, changed: Vec<TheoremRow>, at:
  DateTime<Utc> }, Followed { by: String, at: DateTime<Utc> } }`
- `pub struct Cursor { pub at: DateTime<Utc>, pub key: String }` with `to_string`/`parse` (base64
  url).
- `pub async fn events(pool: &PgPool, scope: Scope, before: Option<&Cursor>, limit: i64) ->
  sqlx::Result<(Vec<Event>, Option<Cursor>)>`: merge, newest first, of: Verified grouped by
  project and day of `first_verified_at` (first two rows); CheckedAgain from `verifications` with
  `runner = 'qed'` on a candidate whose project already had verified theorems before the run,
  grouped by project and day; Followed from `follows.created_at` where the followee is the scope's
  account (You) or a followee of it (Following). All only uses Verified.
- Plan tests for each of the three sub-queries with `enable_seqscan=off`.

- [ ] **Step 1: Write failing tests**: following two owners yields Verified events for both,
  newest first, `count` equals rows that day, `first.len() <= 2`; a sweep verification yields
  CheckedAgain with `still` equal to verified results; B follows A → A's `You` scope has
  `Followed { by: "b" }`; paging with the cursor returns disjoint pages whose union is the whole list.
- [ ] **Step 2–4:** run (FAIL), implement, run (PASS).
- [ ] **Step 5: Commit** `feat(core): derive feed events`.

### Task 7: Signed-in home

**Files:**
- Modify: `crates/qed-web/src/pages/home.rs` (signed-in branch renders home), `pages/feed.rs`
  (becomes the home renderer; `/home` 308 to `/`), `web/templates/feed.html` → rename
  `web/templates/home_signed_in.html`, `web/static/site.css`,
  `crates/qed-core/src/read/verifications.rs`, `crates/qed-core/src/db/follows.rs`
- Test: `crates/qed-web/tests/follows.rs`, `crates/qed-web/tests/landing.rs`

**Interfaces:**
- `pub async fn verifications::recent_for(pool, logins: &[String], native_owner: Option<Uuid>,
  limit: i64) -> sqlx::Result<Vec<RecentRun>>` (adds `kernels: serde_json::Value` to `RecentRun`
  for `pages::marks`/`strip_html`). Outcome words: pass → "Passed", fail with one rejecting kernel
  → "Rejected by one kernel", fail with build reason → "Failed to build", fault → "QED fault",
  queued/running candidate → "Queued"/"Running".
- `pub async fn follows::suggestions(pool, account: Uuid, limit: i64) -> sqlx::Result<Vec<Suggestion
  { handle: String, verified: i64, follows_you: bool, field: Option<String> }>>`: not followed, not
  self; those following you first, then by verified count.
- Query `?feed=all|you`; default `Following`, or `All` when the account follows nobody.
- Left column for an account with nothing: "No projects yet." and the "Verify a repository" action.
- Right column: `st.counts()` line as on the signed-out page; up to 3 suggestions with Follow /
  Follow back (`back=/`); "Most used this week" from `read::explore::page(.., Order::Rising, .., 3,
  ..)`; Fields from `st.field_sizes()` without zero rows, box hidden when all zero.
- Below 768 px: one column; runs as a horizontally scrolling list with `tabindex="0"` and a label.

- [ ] **Step 1: Write failing tests** (update `following_fills_home_and_the_mark_leads_there`):
  signed-in `/` → 200 with three landmarks `aside[aria-label="Your work"]`, `main`,
  `aside[aria-label="Registry"]`; `/home` → 308 `/`; account following nobody → `aria-current`
  on "New across QED"; a claimed repo with a failed run shows "Rejected by one kernel" and a strip;
  suggestions show even when the feed has events; brand-new account sees "No projects yet."; HTML
  `< 49_152` bytes; response `Cache-Control: private, no-store`; signed-out `/` unchanged (existing
  landing tests pass).
- [ ] **Step 2–4:** run (FAIL), implement, run `cargo test --all` (PASS).
- [ ] **Step 5: Browser check** 390/1280, light/dark, keyboard. Screenshots for the PR.
- [ ] **Step 6: Commit** `feat(web): signed-in home with your work and the feed`.

### Task 8: API and MCP

**Files:**
- Modify: `crates/qed-web/src/lib.rs` (api router), `crates/qed-web/src/api.rs`,
  `crates/qed-web/src/responses.rs`, `crates/qed-web/src/openapi.rs`, `crates/qed-web/src/mcp.rs`,
  `docs/api.md`, `docs/mcp.md`, `skill/qed/SKILL.md`, `web/templates/connect.html`
- Test: `crates/qed-web/tests/openapi.rs`, `crates/qed-web/tests/site.rs`

**Interfaces:**
- `GET /api/v1/accounts/{handle}` → `r::Profile { handle, kind, display_name, biography,
  affiliation, location, website, orcid, github, canonical_url, avatar_url, claimed: bool,
  followers, following, verified, conditional, uses, last_checked, pinned: Vec<r::TheoremRef> }`;
  404 with the API's usual error shape and next step.
- `PUT /api/v1/account/profile` body `ProfileInput` (authenticated via `native::authenticate`),
  returns `r::Profile`; 422 with `FieldError` text.
- `GET /api/v1/feed?tab=following|all|you&after=` (authenticated for following/you) →
  `r::Feed { events: Vec<r::FeedEvent>, next_cursor }`.
- MCP tools `get_profile {handle}` (read-only) and `get_feed {tab, after}`.
- Add `tab` to `PARAMS`.

- [ ] **Step 1:** add calls to the tables in `answers_match_the_generated_schemas` and the bad-args
  table (unknown handle, `tab=x`), run — FAIL.
- [ ] **Step 2:** implement, update the docs the doc test reads, run `cargo test --all` — PASS.
- [ ] **Step 3: Commit** `feat(web): profiles and the feed in the API and MCP`.

### Task 9: Search engines, budgets and the browser check

**Files:**
- Modify: `crates/qed-web/src/seo.rs` (sitemap pages use `owners::page`, only accounts and owners
  with verified results), `crates/qed-web/tests/e2e/check_site.py` (page map: `/leanprover-community`,
  `/leanprover-community/results`; a signed-in mode when `QED_E2E_COOKIE` is set adding `/` and
  `/settings`), `crates/qed-web/tests/site.rs` (budgets), `design.md` (record the approved signed-in
  home and profile)
- Test: `crates/qed-web/tests/site.rs`

- [ ] **Step 1:** tests: sitemap lists `/leanprover-community`, never `/@…` unless reserved; profile
  and signed-in home `< 49_152` bytes and under the list-page server-time budget; run — FAIL.
- [ ] **Step 2:** implement; run `cargo test --all` — PASS; run the e2e script against
  `scripts/dev.sh` (`docs/web.md:234`) with `--quick` and with a dev cookie — zero axe violations.
- [ ] **Step 3: Commit** `test(web): budget and check the new pages`.

### Task 10: Live on qedsquare.com

- [ ] **Step 1:** each PR merged by the train; `gh run list --workflow Images` green for the merge.
- [ ] **Step 2:** `curl -s https://qedsquare.com/api/v1/version | jq -r .commit` equals the last
  merge commit (wait for the stubbi/cloud pin PR and Flux; `scripts/check-production.sh`).
- [ ] **Step 3:** live checks: `/stubbi` 200 with canonical `/stubbi`; `/@stubbi` 308 → `/stubbi`;
  `/stubbi/results`, `/stubbi/cite.bib` 200; `/api/v1/accounts/stubbi` matches the page;
  `/home` 308 → `/`; `/learn` still the courses; an avatar URL answers `image/png`.
- [ ] **Step 4:** signed-in check: the owner (or a browser session the owner opens) loads `/` and
  `/settings` at 390 and 1280; screenshots in the final report.
