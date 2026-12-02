# Web status

State of `qed-web` on branch `web`, 2 Dec 2026. The site, the REST API and the MCP server run
against the development fixtures of `qed-seed`; nothing here has seen a production run of the
engine.

## What works

- Every address in [web.md](web.md): home, theorem pages, projects with namespace and module
  browsing, sources, fields, search with "Has this been proved already?", CI-style run pages with
  step logs and server-sent events, the log with its signed head and the commands to check it,
  submit and submission status, about, API, MCP, data, witness and status pages. Each page has a
  markdown form at `.md` or `Accept: text/markdown`.
- Statuses: only verified and conditional theorems are listed, linked from lists, put in sitemaps
  and indexed. Everything else is `noindex` in a meta tag and in `X-Robots-Tag`.
- SEO: canonical URLs, titles that name the thing, descriptions from content, JSON-LD
  (`Organization` and `BreadcrumbList` site-wide, `SoftwareSourceCode` on theorems, `Dataset` on
  `/data`), a sitemap index with id-range shards, Atom feeds, Open Graph images rendered with resvg
  and cached, `/llms.txt`, OpenSearch, IndexNow key file and hook, `qed.show` answering 301 to
  `qed.so`, and one switch (`QED_AI_TRAINING=disallow`) for AI training crawlers.
- REST API `/api/v1` with an OpenAPI 3.1 document at `/api/openapi.json`, JSON errors with
  `code`, `message` and `next`, keyset cursors, rate limits with `RateLimit-*` headers, CORS for
  GET. MCP at `/mcp` (streamable HTTP, stateless) with nine annotated tools, resources for theorem
  pages, and a generated `server.json` for `so.qed/qed`.
- PISA behind a trait, with a fake that says it is one in every answer.
- Design: the QED wordmark and square, the six-square kernel strip, light and dark themes,
  self-hosted subset fonts, one stylesheet, one script of 3.8 kB, every page usable without it.
- Observability: JSON logs in production, request tracing, Prometheus metrics at `/metrics`
  (requests, latency, listed theorems, log size, fixtures present, age of the summary views).

## Scale

Built for millions of declaration pages:

- No query pages by `OFFSET`; a unit test fails if one does. Lists continue after the last row's
  key: a name, a date and id, or a search score and id.
- Counts come from summary views (`migrations/0103_web_scale.sql`) that qed-web refreshes
  concurrently every five minutes under an advisory lock. Pages show when they were counted.
- Search ranks at most 2,000 matches found by the GIN index on `theorems.search` and a byte-order
  index on names. It first asks for every word, each as a word start, then for any word when
  nothing matches all of them, and says which.
- A project page lists by name, by namespace (60 largest shown, with a jump to any name), by
  module (one level at a time, a single root skipped), and by status.
- Sitemap shards are id ranges of 45,000, cut from a partial index and cached ten minutes.
- "Used by" counts to 1,000. Statement lookup uses an index on the normalised statement text and
  ranks close statements among at most 2,000 that share its words.
- `tests/site.rs` checks that each of these query shapes can be served by its index.

Measured with 600,600 listed theorems in one project (1.9 GB of Postgres 16, debug build, warm):
every page and API route between 2 and 71 ms, a 45,000-URL sitemap shard in 705 ms. The same
database before this work: 3.2 s for the home page, 6.4 s for a name search, 22 s for a statement
lookup. The table is in [web.md](web.md#at-millions-of-theorems). Refreshing all summary views took
6 s at that size; at 10 million theorems it should take about 100 s, which still fits the
five-minute interval but has not been measured.

Not done for scale:

- Measured at 600,000, not at 10 million, and only on one machine. A test with several projects
  of Reservoir's shape (thousands of small projects) has not been run.
- Search ranking for a very common single word is the best of the first 2,000 matches found, not
  of all matches. If that is not good enough, a dedicated index (tantivy, in-process or as its own
  service) is the next step; it needs an ADR.
- The OG image cache and rate limits live in each process. With many replicas a shared cache in
  front (the CDN) is needed for images, and limits are per replica.
- Sitemap shards are rendered on each request (705 ms at 45,000 URLs). A CDN should cache them.

## Agent experience

- `search_theorems` / `GET /api/v1/theorems`: each item has the slug (stable id), statement,
  status, non-standard axioms, kernel count and the id of the verification behind it. Cursors are
  keyset positions, so they stay valid while theorems are added. `total_is_lower_bound` and
  `matched` say how complete the answer is.
- `find_statement` / `/api/v1/statements/find`: exact matches by type hash, then by statement text,
  then the closest verified statements. With `get_theorem` (statement, axioms, kernels, the listed
  theorems it uses, up to 50 that use it, its runs) and `get_verification` (steps, logs, attestation,
  log entry, signed head), "is this proved, and on what evidence" takes two or three calls.
- Every error names what went wrong and what to do next. MCP tool errors set `isError` and carry the
  same `{code, message, next}`.

Missing: a batch call for many names at once, and a field selector to shrink `get_theorem` (it is
9 kB for a Mathlib theorem with its uses).

## Page weights and times

Dev server, debug build, fixture database (402 theorems):

| Page | Brotli | Raw | Time |
| --- | --- | --- | --- |
| `/t/mathlib/Nat.exists_infinite_primes` | 6,142 B | 22,114 B | 22 ms |
| `/` | 5,010 B | 19,526 B | 8 ms |
| `/p/mathlib` | 7,139 B | 51,063 B | 20 ms |
| `/search?q=prime` | 4,924 B | 28,893 B | 16 ms |
| `/log` | 4,667 B | 15,971 B | 49 ms |

The site test fails when any of these is over 50 kB compressed or the theorem page takes over
1.5 s.

## Screenshots and browser checks

`crates/qed-web/tests/e2e/check_site.py` loads 30 page types in Chrome at 390 and 1280 px in light
and dark (and at 320, 768 and 1920 in a full run), checks for sideways scrolling, targets under
24 px, more than one `h1`, visible focus, and runs axe-core with the WCAG 2.2 A and AA rules. Last
run: 0 problems at 390 and 1280 px (120 page loads), after the full run of 260 page loads earlier
the same day also had 0. I looked at the project page (new layout), a pair theorem, the home page,
submit and status at 1280 and 390 px.

## Decisions for the lead

1. `qed-core`: I added `pub mod read;` to `lib.rs` and `sqlx`, `chrono`, `uuid` to its
   `Cargo.toml`. Nothing else in the engine's files changed.
2. `stats::refresh` is the one write in `read/`: it refreshes the summary views. It could move to
   the worker; the web process does it now so that the views exist without a worker.
3. The summary views and indexes in `0103_web_scale.sql` assume the engine's table and column
   names as of `0001_registry.sql`. The engine's draft `0002_engine.sql` (uncommitted when I read
   it) adds `visibility` columns, `runs`, `run_steps`, `run_log_chunks`, `log_head_anchors`,
   `witness_runs` and `statement_sha256`. The web reads steps, logs, witnesses and Rekor entries
   adaptively, but does not yet read those names, and does not yet filter `visibility = 'private'`.
   Both need a change once the engine lands its schema.
4. Submission writes live in `crates/qed-web/src/submit.rs`. They belong in a `qed-core` function
   owned by the engine.
5. `docs/architecture.md` (yours) and the comments of `migrations/0001_registry.sql` (the engine's,
   already applied, so an edit would change its checksum) still name the catalogues the owner wants
   kept internal. The only remaining mention in my lane is the seed's repository URL
   `github.com/lefttosolve2/open-math-agents`, which is provenance.
6. `deny.toml` at the workspace root and `scripts/dev-db.sh`, `scripts/dev.sh` are mine; take them
   or move them.

## Standards not met, and why

- sqlx compile-time checked queries: the read queries use runtime `query_as`. Several are built
  from parts (filters, cursors) and several read the engine's tables as `jsonb` while that schema
  settles. Converting the fixed ones to `query_as!` needs `DATABASE_URL` or an offline `.sqlx`
  cache in CI.
- OpenAPI generated from code: it is written by hand. A test fails when a route of the API router
  is missing from it, or the other way round.
- OpenTelemetry traces: tracing spans and JSON logs exist; no OTLP exporter is wired.
- `cargo deny check advisories` could not fetch the advisory database from this sandbox; licences,
  bans and sources pass.
- `POST /api/v1/witness-runs` answers 503 until the engine defines the witness format and table.
- Rekor entries show only when a head carries one; the fixtures have none.
