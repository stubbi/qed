# Signed-in home and profiles

Status: approved mockups of 18 Dec 2026. This document turns them into a design.

## Why

Signed in, `/` redirects to `/home`. That page lists results first verified in the past 30 days in
repositories of the accounts you follow. When there are none, it shows up to eight owners to follow
and nothing else. The owner's own words: it is too empty, and it does not show what QED is.

The profile at `/@stubbi` shows a handle, a name, a join date, the GitHub login, a follow button and
a list of results. It has no avatar, biography, affiliation or links. The owner wants profiles at
`/stubbi`, with a richer identity, using GitHub's profile as a reference and improving on it where
we can.

Both pages are a first impression for a signed-in person. The home page should be useful every day
to someone who both maintains projects and reads results. The profile should be a page a
researcher links from a CV.

## Goals

- Signed-in home shows, on one screen, your own work, what is new from people you follow and the
  wider registry. It is never empty while the registry has a public result.
- Profiles live at `/{handle}`, with an avatar, a biography, an affiliation, a location, a website,
  an ORCID iD, follower counts, pinned results and a record of activity.
- Every new thing on either page is also in the API and over MCP (principle 5).
- The pages work without JavaScript, meet WCAG 2.2 AA at 390 and 1280 px in light and dark, and
  stay fast at millions of results and thousands of accounts.

## Non-goals

- The signed-out home page. The copper registry hero stays as designed in `design.md`.
- Organization profiles beyond what an owner page already shows. They get the same layout, but
  editing an organization's profile is later work.
- Notifications, email digests and direct messages.
- Claiming GitHub organizations and admin roles. ADR 0013 plans them; they stay separate work.
  Until then "your projects" means the repositories of the GitHub login you claimed and your QED
  native projects. (Builder's call, accepted.)
- Discussions on the feed. Discussions keep their current pages.

## Anti-goals

These would make the change a failure even if it works:

- A count, a ranking or an event that does not come from a query. No invented activity, no
  estimates shown as facts.
- Anything on a profile that reads as QED vouching for the person. The profile describes the
  account. Verification statuses stay on results.
- A profile field that can carry a link or an image into another page without our checks:
  external images loaded from third-party hosts, or HTML in a biography.
- The square used for anything other than its uses in AGENTS.md.

## The mockups

The approved mockups are in the brainstorming session. Their content is recorded here so that the
design does not depend on them.

### Signed-in home, `/` at 1280 px

Signed in, `/` renders the home page directly. `/home` redirects permanently to `/`. Three columns:

**Left, your work.** Avatar, name, handle and verified count. Then **Your projects**: each project
whose repository belongs to a GitHub owner the account has claimed (`owner_claims`), and each QED
native project of the account, with the kernel strip of its latest run, its verified and
conditional counts and the date QED last checked it. A project waiting for a run shows **Queued**
and its position when the queue reports one. Then **Recent runs**: the last five runs of those
projects, each with its kernel strip, its outcome in words (Passed, Rejected by one kernel, Failed
to build, Queued) and its date. A **Verify a repository** action leads to the existing submit flow.

**Middle, the feed.** Three tabs, each a link with its own URL, so they work without JavaScript:

| Tab | URL | Shows |
| --- | --- | --- |
| Following | `/` | Events from accounts and owners you follow, newest first |
| New across QED | `/?feed=all` | Events from every account, newest first |
| Your activity | `/?feed=you` | Events about your own projects and account |

If you follow nobody, the default tab is New across QED.

Feed events, each from a query:

- **Results verified.** One event per project and run: "@mkuhn verified 12 results in
  mkuhn/analysis-notes". The first two results are shown as the usual result cards, then a link to
  the rest.
- **Checked again.** A scheduled re-verification finished: "QED checked stubbi/qed-examples again
  with Lean 4.26. It passed." or "It did not pass.", linking the run page, which lists every
  result. The event shows only what the run itself recorded, so an old event never changes when a
  later run replaces the latest verdicts.
- A count of results in one event is exact up to 10,000 and reads "more than 10,000" above that.
- **Followed you.** Only in Your activity and in Following when the follower is someone you follow.

**Right, the registry.** The verified count with its counted time, as on the signed-out page.
**People to follow**, always shown, up to three: accounts and owners you do not follow, preferring
those who follow you, then those with the most verified results. Each has a Follow button, or
Follow back. **Most used this week** from Explore's ranking. **Fields** with their counts. A
field with no results is left out. The box is hidden when no field has results.

### Signed-in home at 390 px

One column. Search, then your projects and runs as a row that scrolls sideways, then the feed tabs
and the feed, then the right column's boxes.

### Profile, `/{handle}` at 1280 px

**Side column, the identity.** Avatar at 240 px. Display name, then the handle. Biography. Edit
profile for the owner, Follow for everyone else. Follower and following counts, each a link to a
list. Then the facts, each shown only when set: affiliation, location, website, GitHub, ORCID iD,
joined date. Then **Cite these results**, the Atom feed and the JSON form of the profile.

**Main column.** Four tabs with their own URLs:

| Tab | URL |
| --- | --- |
| Overview | `/{handle}` |
| Results | `/{handle}/results` |
| Projects | `/{handle}/projects` |
| Certificates | `/{handle}/certificates` |

The overview has four numbers: verified results, conditional results, uses by other results and the
date QED last checked any of the account's projects. Then **Pinned**: up to six results the owner
chooses. Until the owner chooses, the most used results are shown and labelled as such. Then the
**activity grid**: one round cell per day, coloured by the number of results first verified that
day. The grid starts at the account's first verified result and covers at most one year, so a new
account gets a small grid with few empty cells. The square is not used for the cells. Then
**Recent activity**: the account's own feed events.

**Unclaimed owners.** For a GitHub owner nobody has claimed, the side column shows the GitHub
avatar, the login, "Not claimed yet" and a link to sign in with GitHub to claim it. There are no
biography, pins or edit action.

### Profile at 390 px

The identity at the top with a 96 px avatar beside the name. Two numbers, then the tabs. The
activity grid is hidden.

## Decisions

### Profiles at `/{handle}`

`/{handle}` serves the profile. `/@{handle}` redirects to it with 308. `/{handle}` is the canonical
URL in the page, the sitemap, structured data and the API.

Top-level paths that the site uses are reserved and can never be handles. The list lives in one
place in `qed-core` and a test fails when a top-level route of `qed-web` is not on it. The list
also holds names we may need later (`settings`, `admin`, `api`, `new`, `login`, `signup`, `docs`,
`blog`, `help`, `support`, `security`, `terms`, `privacy`, and similar).

A GitHub owner whose login is reserved keeps its page at `/@{login}` and is never redirected. A QED
account that already holds a handle now on the list keeps `/@{handle}` the same way, and its settings
page offers a rename. No account is renamed by force. The reserved-list test checks routes, not
data.
Choosing a reserved name as a handle is refused with a message that says the name is reserved for a
QED page.

This changes ADR 0013, which puts handles and logins at `/@name`. A short ADR records the move, the
reserved list and the exception above.

### Follows point at identities

`follows` stores a lower-case name today. A follow of a name that belongs to an account or a claimed
owner gains that identity's id, backfilled by an additive migration, so a rename or a later change of
who holds a name never moves a follow to someone else. A follow of an unclaimed GitHub owner stays a
follow of the login, as GitHub itself treats it, and gains the identity when the owner is claimed. Feed and suggestion queries join on the id.

### Profile fields

New columns on the account, all optional:

| Field | Rule |
| --- | --- |
| Biography | Plain text, at most 160 characters; no HTML, no Markdown; links are not made clickable |
| Affiliation | Plain text, at most 100 characters |
| Location | Plain text, at most 60 characters |
| Website | One `https` URL, at most 200 characters; shown with `rel="me ugc nofollow"` |
| ORCID iD | Checked against the ISO 7064 check digit; links to `https://orcid.org/{id}` |
| Pinned results | Up to six result ids that belong to the account |

The ORCID iD is shown as entered by the owner and labelled as such until it is confirmed through
ORCID's sign-in. Confirming it is later work.

### Avatars

QED serves every avatar itself. No page loads an image from another host.

- Avatars are stored in Postgres as `bytea`, two sizes per account: the 460 px image at most 512 KB, the 96 px image at most 128 KB. Pages use the 96 px image wherever a picture is shown small.
  This needs no new infrastructure. A move to object storage is a later measurement's decision.
- Dimensions and memory are checked before decoding, so a hostile file cannot exhaust the process.
  Decoding runs in the web process behind the upload size limit.
- GitHub avatars are fetched by a background task in the site, which already holds the GitHub
  client, never inside a page request. Until the task has stored one, the page shows initials.
- Decoding uses the `png` and `zune-jpeg` crates and resizing uses `tiny-skia`, all already in the
  build through `resvg`, so no new dependency is added.
- On sign-in with GitHub, QED queues a fetch of the GitHub avatar at 460 px.
- The owner can upload a PNG or JPEG of at most 2 MB. QED decodes it, crops it square, resizes it
  to 460 and 96 px, re-encodes it as PNG without metadata and stores the result. The original is
  not kept.
- Unclaimed owners get their GitHub avatar the same way: a page read queues a fetch when none is
  stored or the stored one is older than a week.
- Without an avatar, the initials are drawn on a colour derived from the handle.

Avatars are served at `/{handle}/avatar.png` (or `/@{login}/avatar.png` for a reserved login) with a
content hash in the URL for caching.

### Cite these results

Gives a BibTeX and a CSL-JSON entry for the profile's verified results as a dataset: author's
display name, the title "Verified Lean results of {name}", QED as publisher, the profile URL and the
date accessed. Entries for single results stay on result pages.

### API and MCP

- `GET /api/v1/accounts/{handle}` returns the profile fields, counts, pinned results and
  `canonical_url`. `PUT /api/v1/account/profile` edits your own.
- `GET /api/v1/feed?tab=following|all|you` returns feed events with the same cursor paging as other
  lists.
- MCP gains `get_profile` and `get_feed` with the same fields.
- The OpenAPI document and its test are updated.

### Search engines

A profile is indexable only when the account has at least one verified result. Its structured data
is `ProfilePage` with a `Person` or `Organization`, `sameAs` the GitHub and ORCID URLs. Home is
never indexed.

## Constraints

- Server-rendered with the existing templates and the one stylesheet. Tabs are links. JavaScript
  adds only what already exists (copying names, the follow button without reload).
- Every list is paged with a cursor. Each query on both pages has an index and a budgeted plan in
  the performance tests. Counts on the profile come from summary tables refreshed like the
  registry count, never from a count over all results on each request.
- Page budgets: home and profile HTML each at most 48 KB uncompressed, server time under the existing
  budget for list pages.
- Writing follows AGENTS.md. The labels in this document are the labels on the page.

## Approaches

Three layouts were considered for the signed-in home:

1. **Maintainer and reader together.** Your work, the feed and the registry side by side. Chosen:
   the owner is both a maintainer and a reader, and an always-filled right column keeps the page
   from being empty when the feed is quiet.
2. **Reader first.** Search, then the feed, then suggestions, with your own projects only on your
   profile. Simpler, but a maintainer cannot see a failed or queued run from home.
3. **Keep the feed and fill the empty state.** Smallest change, but the page is still empty as soon
   as one item arrives and the follow suggestions disappear.

For profiles, a single page with sections was weighed against tabs with their own URLs. Tabs won
because results and projects need paging, and each list gets a linkable, indexable URL.

## Left to the builder

- How events are stored or derived. A view over existing tables is preferred if its plan stays
  within budget.
- The ordering of New across QED beyond newest first.
- The queue reports no position today, so a waiting project shows **Queued** without one.
- Small layout and spacing choices within the mockups and `design.md`.

## Coordination

The `feat/accounts-and-github` branch has an older profile with similar fields at `/u/{handle}`. It
is not merged and is based on an account model that `main` no longer uses. This work ports what
fits from it and does not merge it.
