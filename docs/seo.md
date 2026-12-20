# Search engines and crawlers

What `qed-web` gives search engines, feed readers and AI crawlers, and the rules behind it. The
research behind these choices is in [distribution.md](distribution.md).

## What is indexed

Only listed theorems and the pages that describe the registry. Everything else carries
`noindex, follow` in a meta tag and in the `X-Robots-Tag` header: verification runs (`/runs/…`),
theorems that failed or have no passing run, Explore with a query or a filter, statement search
results, discussions, the workspace, sign-in and settings pages, and error pages. Robots.txt allows every crawler, so that they can read the `noindex`.
`crates/qed-web/tests/site.rs` checks both lists on every run, checks that no listed page links to
an unlisted theorem, and that the sitemaps hold exactly the listed theorems.

## Every page

- `<title>` names the thing: `Nat.exists_infinite_primes · Mathlib · QED`.
- `<link rel="canonical">` on the configured origin, `https://qedsquare.com` in production. Query strings
  that only filter or page are not canonical.
- A meta description from real content: the theorem's name, repository, date of the run and the
  start of its Lean statement.
- Open Graph and Twitter card tags with a generated 1200 × 630 image (below).
- JSON-LD with an `@graph`: the site's `Organization` on every page, a `BreadcrumbList` on theorem
  pages (QED, Explore, the theorem), and the page's own node.
- `<link rel="alternate" type="text/markdown">` on pages that have a markdown form, and the site's
  Atom feed.

## Structured data

| Page | Type | Why |
| --- | --- | --- |
| Home | `WebSite` with `SearchAction`, `Organization` | Sitelinks search box; the site's identity |
| Theorem | `SoftwareSourceCode` with `codeRepository`, `programmingLanguage` Lean 4, `license`, `dateModified` the last run | A Lean theorem is source code that a machine checked. `ScholarlyArticle` would claim an article, `ClaimReview` would judge the claim (against principle 2), and `MathSolver` is for solver tools. |
| `/connect` | `Dataset` with `DataDownload` for `/data/theorems.jsonl`, `/data/log.jsonl` and the API, and `TechArticle` | The one dataset on the site, for Google Dataset Search |
| About | `AboutPage` | |

Runs carry no type of their own: they are evidence for a theorem page.

## Sitemaps

`/sitemap.xml` is a sitemap index: `/sitemaps/pages.xml` (home, Explore, About, Press, Connect and
Lean versions), `/sitemaps/profiles-{n}.xml`, `/sitemaps/theorems-{n}.xml`, `/sitemaps/projects-{n}.xml`
and `/sitemaps/releases-{n}.xml`. A profile is listed when QED
verified a result of its projects, the same rule as its `noindex`; each profile file is a range of
handles that held 45,000 profiles when the files were cut. Each shard is a range of listed
theorem ids that held 45,000 theorems when the shards were cut, so a theorem stays in the same file
and a shard can take new theorems before it reaches the limit of 50,000. The cut is cached for ten
minutes so that the index and its shards agree. Every theorem URL has a `lastmod` from its last run.

`/sitemaps/projects-{n}.xml` lists the project pages QED indexes. `/sitemaps/releases-{n}.xml`
lists QED's own projects: the latest release of each, the one its bare address shows, at the
address pinned with `?release=` that its canonical names, then each theorem in it, with the
release's date as `lastmod`. When the latest release is withdrawn, the project leaves the file,
even if an older release was not withdrawn. Older releases keep their addresses but are not listed,
so each theorem has one listed page. Rows are keyed by address and the theorem's place in the
release, and a shard reads only the projects in its range. Release pages and the theorem pages in
them have Markdown copies at the path with `.md` before the query, or with
`Accept: text/markdown`. A name that itself ends in `.md` keeps its page; its copy then needs the
`Accept` header.

## Feeds

`/feed.xml` lists the 50 theorems QED verified most recently for the first time, one entry per theorem. Each entry's id includes the run, so a re-verification is a new entry.

## Open Graph images

`/og/site.png` and `/og/{owner}/{repo}/{name}.png` are drawn as SVG and rendered
to PNG with resvg, using the site's own fonts, and kept in memory by theorem and run date. Both use the
document shell's charcoal and warm white. A theorem card has the wordmark, the owner and
repository, the Lean name, the start of the statement, the six kernel squares with their
names, and the date. Unlisted theorems get the site card.

## llms.txt and markdown

`/llms.txt` follows llmstxt.org: an H1, a summary, and links to markdown copies of the API, MCP,
submit, log, witness, sources and about pages, which are served at `/{page}.md`. Theorem and project
pages answer `Accept: text/markdown` and `.md`.

## IndexNow

The key is `QED_INDEXNOW_KEY`, or 32 hex digits derived from `QED_SECRET`, and its file is served at
`/{key}.txt`. With `QED_INDEXNOW_ENABLED=1`, qed-web tells IndexNow once a minute about theorem
pages whose status, statement or visibility changed (`seo::send_changed_pages`, migration 0444):

- Triggers on `theorems` (status, statement, visibility) and `projects` (visibility) queue the
  theorem in `indexnow_queue`. A row appears when its change commits, however long the
  transaction ran.
- A round claims up to 10,000 rows for five minutes, sends the pages whose theorem and project are
  public and that were listed once, and deletes the rows it claimed. A private theorem's address is
  never sent.
- When IndexNow refuses, the rows stay; the next round after the claim runs out sends them, after
  `Retry-After` on a 429 and ten minutes otherwise. A change during a round queues its row again
  with a newer time, and the round leaves it.
- A re-check that changes only the date queues nothing. Pages listed before migration 0444 were
  not queued; the sitemaps carry them.
- Migration 0449 queued every listed public theorem once, when theorem pages moved to readable
  addresses (#359), so that IndexNow learns each new canonical address.
- `/metrics` shows `qed_indexnow_queued` (counted up to 100,000) and `qed_indexnow_oldest_seconds`.
  A lasting refusal other than 429 (a key file IndexNow cannot read, a host it does not accept)
  holds the oldest rows and everything behind them, so an alert on `qed_indexnow_oldest_seconds`
  above a day belongs with `QED_INDEXNOW_ENABLED` in the deployment.

`POST /internal/indexnow` with `Authorization: Bearer $QED_INTERNAL_TOKEN` and
`{"theorems": ["mathlib/Nat.Prime.two_le"]}` or `{"urls": ["/p/mathlib"]}` sends pages by hand.
Without `QED_INDEXNOW_ENABLED` it logs what it would send and answers `{"sent": 0, …}`.

The deployment must let qed-web reach `api.indexnow.org` on port 443.

## Robots and AI crawlers

```text
User-agent: *
Allow: /
Disallow: /internal/

Sitemap: https://qedsquare.com/sitemap.xml
```

`QED_AI_TRAINING=disallow` adds a `Disallow: /` group for GPTBot, ClaudeBot, Google-Extended,
Applebot-Extended, CCBot, meta-externalagent and Bytespider, which leaves search crawlers alone. The
owner decides whether to set it.

## Hosts

`qedsquare.com` is the canonical host. `qedsquared.com`, `qedsquare.org`,
`qedsquared.org`, `qed2.org`, `qed.so` and `qed.show`, with their `www` names,
redirect to the same path and query on `https://qedsquare.com` with HTTP 308.
The application owns these redirects (`QED_REDIRECT_HOSTS`); the ingress routes
all names to it after the canonical-origin cutover.

Existing clients keep direct access to `/api`, `/api/*` and `/mcp` on `qed.so`.
The MCP Registry lists QED as `com.qedsquare/qed`, proven by the `v=MCPv1` TXT
record on qedsquare.com. `/.well-known/mcp-registry-auth` on `qed.so` is kept for
old links and proves nothing the registry still uses.

## Speed

Measured on the development data with `curl` against a debug build on this machine. Sizes are the
HTML only, compressed with Brotli as the server sends it; fonts, the stylesheet and the script are
cached for a year after the first page.

The numbers are in [web-status.md](web-status.md). The site test fails if the theorem, home,
project, search or log page is over 50 kB compressed or the theorem lookup stops using an index.
