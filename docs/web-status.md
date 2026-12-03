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
  GET. MCP at `/mcp` (streamable HTTP, stateless) with twelve annotated tools, each with an output schema, resources for theorem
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

- Every theorem has one shape over REST and MCP: `project`, `name`, `slug` (the stable id),
  `statement` (the declaration as Lean checked it), `status`, `checked_at` (when the run behind the
  status finished), `polarity`, `first_verified_at`, `last_verified_at`, `nonstandard_axioms`,
  kernel counts and `verification` (`id`, `url`, `api_url`). `get_theorem` adds fields to the same
  shape; every reference to another theorem carries `project` and `name`. Every MCP tool's input
  and output schemas are generated from the types it reads and writes; it refuses arguments that do
  not fit, naming the argument and what it must be. The REST API refuses unknown query parameters
  and names the ones it takes.
- Field selection (issue #7): every REST read of records takes `fields`, and the MCP tools that
  return theorems, runs, projects and submissions take `detail` (`concise` for lists, `full` for
  single reads by default). Status, `checked_at` and `polarity` stay in every theorem shape. A record type marks on
  its own fields which are always sent and which are concise (`crates/qed-web/src/select.rs`); the
  valid names, the OpenAPI `fields` parameter, the `required` lists and the MCP output schemas
  follow from those marks, so a new field needs no other change to be selectable.
- Batches: `get_theorems` / `POST /api/v1/theorems/batch` for up to 100 theorems by project and
  name, `find_statements` / `POST /api/v1/statements/find/batch` for up to 50 statements. One answer
  per item, in order: the record or an error with `code`, `message` and `next`. A batch counts one
  read (one MCP request) per item.
- `search_theorems` / `GET /api/v1/theorems`: an exact name, the start of a name and the last part
  of a name are found through name indexes before the 2,000 matches by words, so a name is found
  at any registry size. Without a query, theorems come by first verification (`sort=last_verified`
  for latest runs), with `first_verified_after` and `verified_after`. Results by meaning come in
  `similar_in_meaning`, with the same filters.
- `find_statement` / `/api/v1/statements/find`: by type hash, then by shape (below), then close
  statements with a score. `parsed: false` when the text does not read as Lean.
- `get_submission`, `list_project_theorems` and `get_step_log` let an agent follow a submission,
  list what a project proved since a day, and read a step's output, all over MCP.
  `list_projects`, `get_project`, `list_fields`, `get_log_entries` and `get_run_file` read
  projects, fields, the log's hash chain and a run's files. `get_build` (REST:
  `/api/v1/projects/{slug}/builds/{commit}`) reads a project at one commit with its runs and its
  listed theorems a page at a time, and `get_status` what `/api/v1/status` gives.
- Errors carry `code`, `message`, `next` and, where QED can tell, `did_you_mean`. Over MCP `next`
  names the tool to call. Project ids match in any letter case.

"Is this proved, and on what evidence" takes `find_statement` (or `search_theorems`), then
`get_theorem` and `get_verification`. "Use it in my project" takes `get_theorem`'s `use`: the
`require` entries pinned to the verified commit, the `import` and the `lean-toolchain` line, as
the theorem page shows them. Runs made before QED recorded a project's package name have none, so
their records give no `require` entry until the project is verified again.

`fields` selects the top-level fields of each record, and for a build those of each of its
theorems. A step list without commands, or a record's runs without their kernels, needs nested
selection, which waits until an agent task shows the need.

### Answer sizes for four agent tasks

Bytes of each answer's `structuredContent`, the JSON an agent reads (the MCP text content is the
same JSON, and the HTTP body carries both). Measured over MCP against the development registry
seeded with `qed-seed --reset` (402 theorems) at `http://127.0.0.1:8801`, with the server built
before issue #7 (at `b1165bc`) and after it, on the same data. The "After" column was measured
again on 3 Dec 2026 at `83826e8`, which has issue #7 and issue #12; only the full answers changed. The HTTP bodies were 307,989 bytes
before and 17,280 after for the 20 names. The 20 names are the first 20 Mathlib theorems by name;
the statement is `theorem t (n : ℕ) : ∃ p, n ≤ p ∧ Nat.Prime p`; the run is the
`qed-dev-examples` fixture's; the search is `prime` with the default limit of 10.

| Task | Before | After |
| --- | --- | --- |
| Check 20 lemma names | 20 calls of `get_theorem`: 145,583 | 1 call of `get_theorems`: 8,304 (`detail: full`: 163,582; 20 calls of `get_theorem`: 163,551) |
| Find a statement | `find_statement`: 3,613 | `find_statement`: 1,396 (`detail: full`: 3,721) |
| Read a verification | `get_verification`: 20,061 | `get_verification` with `detail: concise`: 1,153 (the default stays full: 20,061) |
| Search | `search_theorems`: 9,992 | `search_theorems`: 4,120 (`detail: full`: 10,352) |

`full` grew by `checked_at` in every theorem, and a full record by `use` (issue #12), about 860
bytes for each listed theorem. `crates/qed-web/tests/batch_reads.rs`
(`concise_answers_stay_small`) fails when the concise answers for these tasks grow past their
budgets, or when the batch of 20 names or the concise run stops being under a tenth of the full
answers.

## "Has this been proved already?"

Today QED compares text. A statement's shape (`crates/qed-core/src/read/statement.rs`) drops
`theorem name` and the proof, names bound variables and universes by position, writes `∀ x : T,`
and `(x : T)` alike, turns an unused hypothesis into an implication, spells `Nat`, `Int`, `Rat`,
`Real` and `Complex` as `ℕ`, `ℤ`, `ℚ`, `ℝ`, `ℂ`, and writes `x.Prime` as `Nat.Prime x` when
`x : ℕ`. Candidates come from the index on the normalised text and from up to 2,000 theorems that
share the statement's words. Equal shapes answer "Probably"; no match answers "No match. QED
compared the statement as text, so this does not mean it is unproved."

The exact path needs Lean. Design for the engine (not built):

1. `POST /api/v1/statements/elaborate` with `{statement, imports, toolchain?}` creates a job and
   answers `202` with `{job_id, poll_url, poll_after_seconds}`; MCP `find_statement` gets
   `elaborate: true` and returns the same job id.
2. The worker runs `qed-verify elaborate` in the sandbox, in the environment of the newest
   verified release of the named imports' project: it writes the statement as
   `theorem _qed_query : <statement> := sorry`, builds it, exports the constant, and hashes the
   exported type exactly as `declarations.type_sha256` is computed. No proof runs; the sorry is
   expected and recorded.
3. The job record holds `{state, type_sha256, environment_id, messages}`. Errors from Lean are
   returned as messages, not verdicts.
4. `GET /api/v1/statements/elaborate/{job_id}` answers with the job and, when done, the matches by
   `type_sha256`. These are exact for that environment, and the answer names the environment.
5. Limits: the check limit (10 a minute per client), a 60 s timeout, results cached by
   `(sha256(statement), imports, environment_id)`.

The engine's draft adds `statement_sha256` to `declarations` and `theorems`. If it is the hash of
the exported type it can serve step 4 directly; the web reads `type_sha256` today.

## What the engine needs to record

For "Definitions it uses" and source links on every declaration page:

- `declarations` rows for every constant a theorem's statement uses, definitions included, from
  the same run, with `kind`, `type_text`, `module`, `file`, `line` (the web reads these already;
  the seed has only theorems).
- `uses` split into the constants the statement uses and those only the proof uses, each with its
  project (`[{project, name}]`), so that a reference to `Nat.Prime` from a Physlib theorem links to
  Mathlib's page.
- The definition's source text at the commit, or its start and end line, so the page can show it
  without a trip to the repository.
- For pairs read from a repository: `statement_path` and `proof_path` in the candidate's
  `upstream` (the seed writes them). Submitted pairs keep their files in `payload.files`.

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

The integration (docs/integration.md) settled 1, 3 and 6: the site reads the engine's tables,
filters `visibility`, and `deny.toml` and the dev scripts stay. 2 and 4 still stand.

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

## Follow-up (review round 1, Low findings not fixed here)

- UX-16: the "more constants" list is folded by design; its summary now says to open it. If the
  finding meant more, it stays open.
- UX-19: code breaks inside words in narrow table columns on `/mcp` and `/data` at 1280 px.
- UX-22: a pair's run page has no real reproduce command; the theorem page has one.
- UX-24: "Used by" shows 50 (the count goes to 1,000), a project page shows 10 builds, and the
  namespace list has no entry for theorems at the top level.
- UX-25: preview images and MCP resources still show the stored type; raw ISO times in places;
  raw LaTeX in authors' titles.
- UX-26: logs do not wrap at 390 px (they scroll in their box).
- UX-27: an empty `/search` shows only the form.
- AX-9: MCP responses carry no rate-limit headers (the MCP transport has no place for them); the
  limit is per address and the error says when to try again.

## Citations and DOIs

ADR 0002 (branch `docs-product-direction`): when theorems get DOIs, theorem pages carry the DOI in
JSON-LD `identifier` and in Dublin Core `DC.identifier`, and offer BibTeX, RIS and CSL-JSON. They
carry no `citation_*` tags. Today pages have BibTeX and plain text, no DOI and no `citation_*` tags.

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
- Rekor entries show only when a head has an anchor in `log_head_anchors`; the fixtures have none.
