# Search engines and crawlers

What `qed-web` gives search engines, feed readers and AI crawlers, and the rules behind it. The
research behind these choices is in [distribution.md](distribution.md).

## What is indexed

Only listed theorems and the pages that describe the registry. Everything else carries
`noindex, follow` in a meta tag and in the `X-Robots-Tag` header: verification runs (`/v/…`), log
entries (`/log/{seq}`), builds, submission status pages, theorems that failed or have no passing run,
search results, later pages and filtered views of a project or field (`?after=`, `?from=`,
`?status=`), module groups that are not modules, sources and fields with nothing listed,
`/status`, and error pages. Robots.txt allows every crawler, so that they can read the `noindex`.
`crates/qed-web/tests/site.rs` checks both lists on every run, checks that no listed page links to
an unlisted theorem, and that the sitemaps hold exactly the listed theorems.

## Every page

- `<title>` names the thing: `Nat.exists_infinite_primes · Mathlib · QED`.
- `<link rel="canonical">` on the configured origin, `https://qed.so` in production. Query strings
  that only filter or page are not canonical, except `?ns=` and `?module=` on a project.
- A meta description from real content: the theorem's name, project, date of the run and the start
  of its Lean statement; a project's count and commit.
- Open Graph and Twitter card tags with a generated 1200 × 630 image (below).
- JSON-LD with an `@graph`: the site's `Organization` on every page, a `BreadcrumbList` wherever the
  page has breadcrumbs, and the page's own node.
- `<link rel="alternate" type="text/markdown">` on pages that have a markdown form, and the site's
  Atom feed.

## Structured data

| Page | Type | Why |
| --- | --- | --- |
| Home | `WebSite` with `SearchAction`, `Organization` | Sitelinks search box; the site's identity |
| Theorem | `SoftwareSourceCode` with `codeRepository`, `programmingLanguage` Lean 4, `license`, `isPartOf` the project, `dateModified` the last run | A Lean theorem is source code that a machine checked. `ScholarlyArticle` would claim an article, `ClaimReview` would judge the claim (against principle 2), and `MathSolver` is for solver tools. |
| Project | `SoftwareSourceCode` | |
| Source, field, lists | `CollectionPage` | |
| `/data` | `Dataset` with `DataDownload` for `/data/theorems.jsonl`, `/data/log.jsonl` and the API, `temporalCoverage` from the first to the last run | The one dataset on the site, for Google Dataset Search |
| About, API, MCP | `AboutPage`, `TechArticle` | |

Runs and log entries carry no type of their own: they are evidence for a theorem page.

## Citations

A listed theorem's page carries its citation for reference managers and harvesters, in forms that
are not `citation_*` tags (docs/distribution.md, ADR 0002):

- Dublin Core in `<head>`, declared with `<link rel="schema.DC" href="http://purl.org/dc/elements/1.1/">`
  as DCMI's DC-HTML describes, without the `profile` and `scheme` attributes HTML5 made obsolete:
  `DC.title` (the citation's title: the Lean name, and the axioms a conditional theorem rests on),
  `DC.date` (the date of the run, W3CDTF), `DC.identifier` (the DOI as a URL once registered, else
  the page), `DC.type` (`Dataset`, from the DCMI Type Vocabulary) and `DC.description` (status,
  date, project, module, commit and run). By its import code, Zotero saves such a page as a
  Dataset with its title, date and description, and its DOI once registered.
  There is no `DC.creator`: Zotero splits a creator without a comma at its last space, so "Mathlib
  contributors" would become a person, given name Mathlib. The citation files carry the authors.
- A `Link` header in the FAIR Signposting profile, level 1: `cite-as`, `type`
  (`SoftwareSourceCode`, as the JSON-LD, and `AboutPage`), `describedby` for BibTeX, RIS, CSL JSON
  and the JSON record, and `license`. Each citation file and the record name the page back with
  `describes`.
- The files themselves (`cite.bib`, `cite.ris`, `cite.csl.json`) carry `X-Robots-Tag: noindex`:
  the page is what search engines index.

An unlisted theorem's page carries none of these.

## Sitemaps

`/sitemap.xml` is a sitemap index: `/sitemaps/pages.xml` (home, lists, projects, sources and fields
with listed theorems, docs pages) and `/sitemaps/theorems-{n}.xml`. Each shard is a range of listed
theorem ids that held 45,000 theorems when the shards were cut, so a theorem stays in the same file
and a shard can take new theorems before it reaches the limit of 50,000. The cut is cached for ten
minutes so that the index and its shards agree. Every theorem URL has a `lastmod` from its last run.

## Feeds

`/feed.xml` lists the 50 theorems QED verified most recently for the first time, one entry per theorem; `/p/{project}/feed.xml` does the same for
one project. Each entry's id includes the run, so a re-verification is a new entry.

## Open Graph images

`/og/site.png`, `/og/t/{project}/{name}.png` and `/og/p/{project}.png` are drawn as SVG and rendered
to PNG with resvg, using the site's own fonts, and kept in memory by theorem and run date. A theorem
card has the wordmark, the Lean name, the start of the statement, the six kernel squares with their
names, and the date. Unlisted theorems get the site card.

## llms.txt and markdown

`/llms.txt` follows llmstxt.org: an H1, a summary, and links to markdown copies of the API, MCP,
submit, log, witness, sources and about pages, which are served at `/{page}.md`. Theorem and project
pages answer `Accept: text/markdown` and `.md`.

## IndexNow

The key is `QED_INDEXNOW_KEY` and its file is served at `/{key}.txt`. The worker calls
`POST /internal/indexnow` with `Authorization: Bearer $QED_INTERNAL_TOKEN` and
`{"theorems": ["mathlib/Nat.Prime.two_le"]}` or `{"urls": ["/p/mathlib"]}` when a page is listed,
changes verdict or is withdrawn. The web server sends the URLs to `api.indexnow.org` in batches of
10,000 when `QED_INDEXNOW_ENABLED=1`, and answers 429 with `Retry-After` when IndexNow asks it to slow
down, so the worker backs off. Without that variable it logs what it would send and answers
`{"sent": 0, …}`.

## Robots and AI crawlers

```text
User-agent: *
Allow: /
Disallow: /internal/

Sitemap: https://qed.so/sitemap.xml
```

`QED_AI_TRAINING=disallow` adds a `Disallow: /` group for GPTBot, ClaudeBot, Google-Extended,
Applebot-Extended, CCBot, meta-externalagent and Bytespider, which leaves search crawlers alone. The
owner decides whether to set it.

## Hosts

`qed.show`, `www.qed.show` and `www.qed.so` answer every request with a 301 to the same path on
`https://qed.so` (`QED_REDIRECT_HOSTS`). The ingress redirects first; the application is the
fallback.

## Speed

Measured on the development data with `curl` against a debug build on this machine. Sizes are the
HTML only, compressed with Brotli as the server sends it; fonts, the stylesheet and the script are
cached for a year after the first page.

The numbers are in [web-status.md](web-status.md). The site test fails if the theorem, home,
project, search or log page is over 50 kB compressed or the theorem lookup stops using an index.
