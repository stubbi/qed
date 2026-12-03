# The site

How `qed-web` is laid out: its addresses, what each page holds, the rules for statuses and
indexing, the design, and how to run it. The REST API is in [api.md](api.md), the MCP server in
[mcp.md](mcp.md), search engines in [seo.md](seo.md).

## Addresses

Every page makes sense on its own for someone who arrives from a search engine: its title names the
thing, breadcrumbs say where it sits, and it links back to search.

| Address | Page | Indexed |
| --- | --- | --- |
| `/` | Search first, what QED is in one paragraph, counts from the database, newly verified theorems (by first verification), fields, sources | yes |
| `/t/{project}/{Lean.Name}` | A theorem. `.md` or `Accept: text/markdown` gives markdown | listed theorems only |
| `/p`, `/p/{project}` | Projects; one project with its namespaces, modules and theorems by name. `?ns=Nat.Prime` or `?module=Mathlib.Data.Nat` narrows it, `?status=` filters, `?from=` jumps to a name, `?after=` continues | the project, a namespace and a module yes; `?status=`, `?from=`, `?after=` and module groups no |
| `/p/{project}/b/{commit}` | One build of a project and its runs | no |
| `/p/{project}/feed.xml` | Atom feed of the project's verifications | |
| `/s`, `/s/{source}` | Sources, and one source with its candidates by state | yes; a source with no listed theorem no |
| `/f`, `/f/{field}` | Fields; mathematics by area from module paths, physics, computer science, newest first (`?after=` continues) | the first page of a field with theorems |
| `/search` | Search by name or words, narrowed by `?project=`, `?field=`, `?status=`, `?mentions=` and `?axiom=` or the same as qualifiers in the box; `?mode=statement` asks whether a statement has been proved already | the empty form only |
| `/v/{id}` | A verification run, shown like a CI run | no |
| `/v/{id}/steps/{n}/log.txt`, `/v/{id}/attestation.json`, `/v/{id}/events` | A step's log, the attestation, server-sent events while a run is in progress | no |
| `/log`, `/log/{seq}` | The log with its signed head and how to check it; one entry | `/log` yes, entries no |
| `/log/key.pem` | The public keys that sign heads | |
| `/submit`, `/submit/{id}` | Submit a repository at a commit, or a challenge and a solution; a submission's status | form yes, status no |
| `/about`, `/api`, `/mcp`, `/data`, `/witness` | What QED checks and what it does not; the API; the MCP server (MCP clients get the server at the same address); the export; how to run a witness | yes |
| `/status` | Queue, workers, PISA and the log, read live | no |

Lean names are one path segment. Everything but letters, digits, `.`, `_`, `-` and `~` is
percent-encoded, so `Nat.succ_le'` is `/t/mathlib/Nat.succ_le%27`.

Room is left for what comes after launch ([product.md](product.md)): a project page will carry a
live map and a follow button above its theorem list, and a theorem page's "Used by" section will
grow into who uses the theorem. Neither changes an address.

## Statuses

Only what QED verified is listed. A theorem's status comes from its latest run.

| Status | Meaning | Where it shows |
| --- | --- | --- |
| `verified` | The latest run passed: every kernel accepted, and only `propext`, `Classical.choice` and `Quot.sound` are used | Everywhere, indexed |
| `conditional` | The latest run passed, and the theorem uses another axiom, which the page names. Kernels that do not support the axiom decline it and are shown as declined | Everywhere, labelled, indexed |
| `failed` | The latest run failed | Its own page and the run, `noindex`, never in a list, a sitemap or a feed |
| `pending` | No run has passed yet, or the latest gave no verdict | As `failed` |

Unlisted pages carry `<meta name="robots" content="noindex, follow">` and the same `X-Robots-Tag`
header. Robots.txt allows everything, so that crawlers can read the `noindex`.

## Search

The box takes words, a Lean name, and qualifiers: `mentions:Real.sin` (a constant the statement
mentions, as Lean checked it; the proof never counts; repeat it or separate names with commas),
`project:mathlib`, `status:verified`, `axiom:Classical.choice` and
`field:mathematics/number-theory`. `qed_core::read::query` parses them, for the page, REST and
MCP alike. A submitted query with qualifiers is redirected to its address with each filter as a
parameter (`/search?q=prime&project=mathlib&mentions=Nat.Prime`), and the parameters that existed
before keep working. Text that reads as a Lean statement is words, so a pasted binder such as
`field:ℕ` is no qualifier. A qualifier typed in the box wins over the form's lists, which show the
filters in force. Every filter in force is listed above the results with a link that removes it;
`mentions` and `axiom` travel with the form as hidden fields. Each result says what it matched:
how the name matched, where each word is (name, the author's title or docstring, statement), the
constants and axioms of the filters. A qualifier that does not parse, or a project, constant or
axiom QED does not have, is explained under the box with the character where it failed and what is
valid, and the text stays in the box to be fixed; the box is marked invalid only when its text is
at fault. A refused search keeps the address's filters: each that reads has its chip and goes
back with the form, and a `mentions` or `axiom` list that does not read has a chip of its own, with
its text and a link that removes it, and is never sent again. The box reads at most 300
characters: a longer text is refused whole, as REST refuses it, and never cut, since a cut could
change a qualifier's value. The box has no `maxlength`, which would cut a paste silently, and count
UTF-16 units where QED counts characters. Search as you type marks the box invalid, with
`aria-describedby` on the message, exactly while the message says its text is at fault. Text that reads as a Lean statement is words, and when it holds a
qualifier the page says that it was read as a word. With `mentions:`, the page says how many listed
theorems have no statement constants recorded, so cannot be searched by them.

Matching a pattern against a statement's conclusion or its subterms on the exported type is the
second step of issue 8. It needs an ADR that chooses the matcher and its cost limits, and is not
built. It would be one more qualifier in `query`, narrowed first by the constants the pattern
names.

## The theorem page

The page a mathematician lands on from a search. In order:

1. Breadcrumbs, the Lean name as the `h1`, the author's title or the first sentence of the docstring,
   labelled as the author's.
2. The six squares of the kernel strip with one sentence: verified (or conditional) on a date,
   how many kernels accepted, and a link to the run.
3. The exact Lean statement, copyable. Constants that have their own pages are links.
4. One line that QED checked this Lean statement and nothing about its informal meaning.
5. The author's docstring, labelled.
6. Kernel verdicts with versions and times; axioms, with any beyond the standard three explained.
7. Verification runs, newest first, like a commit's checks: result, kernels, date, environment, log
   entry. A run whose statement differed from today's says so.
8. Proof source at the verified commit; "Uses" (listed theorems first); "Used by"; related
   statements.
9. Use it: the `lean-toolchain` line first, then the `require` entry for `lakefile.toml` (at the
   end of the file, in place of any other entry for the same package) and for `lakefile.lean`,
   pinned to the verified commit with the package name the project's lakefile declares, the
   `lake update` command, the `import` line and a `#check @Name` line, each block with a copy
   button. The package name is the one QED's reader found in the run's fetch sandbox
   ([verification.md](verification.md#the-trust-boundary)); a run made before QED recorded it, or
   a lakefile whose name QED cannot read, gives no `require` entry, and the block says where the
   name is. QED never guesses it. A project with no repository address gets no `require` entry
   either, and a missing import or `#check` line comes with the reason. For a challenge and
   solution pair the block says that the files are not a library and links them.
   `crates/qed-web/src/lake.rs` writes the lines for the page, its markdown copy, the API and MCP,
   and escapes every value for TOML, Lean and the shell.
10. Check it yourself: commands that need only Lean's tools, ending with the attestation's hash.
11. Citation (BibTeX and plain text) and the badge.

The rail holds the record (status, last and first run, log entry), the project with its credit and
licence, the environment (toolchain, package revisions, image digest, verifier), and links to the
JSON and markdown forms.

## The run page

`/v/{id}` reads like a CI run: a header with the result, duration, trigger, subject and environment;
the ordered steps (fetch, resolve, build, export, one step per kernel, axiom check, comparator for
pairs, seal), each with a status square, duration, exit code, image digest and its full log. A log
has line numbers that are links (`#step-4-L120`), ANSI colours, find, copy and download, and says
when QED kept only part of it. Failed steps open by themselves. While a run is in progress the page
follows it through server-sent events, and pages without JavaScript reload every ten seconds.

Below the steps: the artifacts (export and attestation hashes, the attestation as stored, its log
entry), the signed head that covers it with its Rekor entry, independent witness runs compared step
by step and hash by hash, the commands to reproduce the run, and the theorems it produced.

Steps and logs are read from the engine's tables when they exist and from the attestation until
then (`qed_core::read::runs`), so the page works on either.

## Design

The identity is one shape: the square at the end of a proof. It follows the wordmark, ends the
theorem-style lead paragraphs, makes the six-square kernel strip (filled: accepted; outlined: not
run; struck: rejected; barred: no verdict), marks empty states, the favicon, the app icons, the
badge and the Open Graph images.

- Type: STIX Two Text for headings and lead paragraphs, IBM Plex Sans for text, JetBrains Mono for
  Lean and hashes. Subset to Latin, Greek and the mathematical symbols Lean uses, served from the
  site as WOFF2 (about 140 kB for the five files, cached for a year). No third-party request.
- Colour: paper and ink with one blue for links and focus; green, amber and red only for results.
  Light and dark follow the system setting. Every text pair passes 4.5:1.
- Layout: a reference work. Tables are ledgers with a heavy rule on top; sections open with a 2 px
  rule. One column on phones, a 330 px rail beside the theorem from 1040 px, 1320 px wide from
  1500 px.
- One stylesheet (`web/static/site.css`) and one script (`web/static/site.js`, under 4 kB): copy
  buttons, find in a log, search as you type, live runs. Every page works without it.
- No inline styles or scripts: the Content-Security-Policy forbids them.

## Accessibility

WCAG 2.2 AA. Landmarks on every page, one `h1`, a skip link, visible 2 px focus rings, targets of at
least 24 px, labels on every field, errors next to the field and summarised at the top. Scrollable
blocks (code, logs, commands) take keyboard focus. Kernel strips have a text label. The browser
checks in `crates/qed-web/tests/e2e/check_site.py` run axe-core on every page type.

## Performance

Pages are rendered on the server from compile-time checked Askama templates in `web/templates`.
Responses are compressed (Brotli or gzip). Assets have content-hashed names and a year's cache.
The site test fails when the theorem, home, project, search or log page is over 50 kB compressed,
or when the theorem lookup stops using an index.

## At millions of theorems

Every list is built so that its cost does not grow with the registry.

- Lists page by keyset: a page continues after the last row's sort key (a name, a date and id, a
  search score and id), never by `OFFSET`. `no_query_pages_by_offset` in
  `crates/qed-core/src/read/mod.rs` fails on an `OFFSET` in any read query.
- Counts come from summary views in `migrations/0103_web_scale.sql`: theorems per project, field,
  namespace (to depth 4) and module, candidates per source and state, and registry totals. qed-web
  refreshes them concurrently at start and every `QED_STATS_REFRESH_SECS` (300); an advisory lock
  lets one replica do it. Pages say when they were counted, and `/metrics` exports
  `qed_summary_age_seconds`.
- Search finds at most 2,000 matches through the GIN index on `theorems.search` and the byte-order
  index on names (`web_theorems_name_c`), ranks only those, and says so when more match.
- A project page lists by name from `web_theorems_project_name`, by namespace as a range of that
  index, and by module through `web_declarations_module`. It shows the 60 largest namespaces and
  the modules one level down, with a form to jump to any name.
- Sitemap shards are id ranges of 45,000 listed theorems, cut from `web_theorems_listed_id` and
  cached for ten minutes.
- "Used by" counts up to 1,000. "Has this been proved already?" finds exact text through
  `web_declarations_statement_key` and close statements among at most 2,000 that share its words.
- `mentions:` and `axiom:` read copies of each theorem's statement constants and axioms on
  `theorems`, with partial GIN indexes, so that one table's indexes combine with words, a project
  and the date order, and grow with the theorems, not with the runs. A list by date counts the
  matches up to 5,000 (`query::FEW`). Few are read from the GIN index, the newest of them chosen by a
  sort on `theorems` before their rows are read. Many are read by a walk of at most 20,000 listed
  theorems by date (`query::WALK_ROWS`), streamed so that it stops at the first page of matches.
  A walk that ends its stretch before the page fills returns what it found, even nothing, with a
  cursor at the last theorem it read, and `walked` says so; the next page reads on. The page shows
  "More results" and says that the next page goes on with older theorems; an empty page without a
  project or a field suggests choosing one, which lets each page reach further back. A full page
  never carries `walked`, even when its stretch ended exactly at `limit` matches. The walk and the read of
  where it stopped run in one repeatable-read snapshot, so a run that commits between them cannot
  move the cursor past theorems the walk never read, or back over ones it did. No page reads more
  than 5,000 matches or 20,000 theorems that pass the other filters, whatever the size of the
  registry. The bound counts those theorems: with `field` or `status`, no index gives their date
  order, so a walk reads the date index until 20,000 of them have passed, or the planner reads
  every theorem of the field and sorts them. These queries run as unnamed statements, so each is
  planned for its own constants, and the project's visibility is checked before a page is chosen.
- The site's database connections stop a statement after 10 s and a wait for a lock after 5 s.
  A search with words, `mentions` or `axiom` that ran past 10 s answers `timeout` (422) and names
  what would narrow it: a word, a project, a field or a rarer constant, as far as the request
  lacks them. Every other stop answers `unavailable` (503) with `Retry-After: 60`: a list with
  nothing to narrow, a theorem, a page, and every lock wait, as while a migration holds a table.
  `qed_statement_timeouts_total` and `qed_lock_timeouts_total` count them apart. The summary
  refresh and the shape requeue run in a maintenance transaction whose limits are 10 minutes.
- The site test checks that each of these queries can be served by its index.

Measured on 2 Dec 2026 with 600,600 listed theorems in one project (the seed's Mathlib theorems
copied 1,560 times, 1.9 GB of Postgres 16), a debug build, warm cache, each route twice:

| Route | Time | Size |
| --- | --- | --- |
| `/` | 13 ms | 19 kB |
| `/p/mathlib` | 53 ms | 49 kB |
| `/p/mathlib?ns=Nat` | 34 ms | 43 kB |
| `/p/mathlib?module=Mathlib` | 37 ms | 11 kB |
| `/f/mathematics` and a later page | 16 to 19 ms | 44 kB |
| `/t/mathlib/Nat.Prime.two_le` (used by 1,000 or more) | 58 ms | 25 kB |
| `/search?q=add` (32,782 matches, capped) | 67 ms | 30 kB |
| `/search?mode=statement&statement=…` | 66 ms | 12 kB |
| `/api/v1/theorems?q=add` | 45 ms | 15 kB |
| `/api/v1/statements/find?statement=…` | 71 ms | 6 kB |
| `/sitemaps/theorems-7.xml` (45,000 URLs) | 705 ms | 5.8 MB |

Before these changes the same database gave 3.2 s for `/`, 2.7 s for `/p/mathlib?ns=Nat`, 6.4 s
for a name search and 22 s for a statement lookup.

The statement filters were measured on 2 Dec 2026 with 601,002 listed theorems, on a machine
shared by four agents (debug build, warm). "Before" is the first design: the constants on
`declarations` (1,201,966 rows, two runs per theorem), read through a semi-join. "After" is the
design above, on 601,002 theorem rows that share the seed's declarations (1.1 GB), with one copy in
ten without constants, one constant in a single statement, and `Scale.old` in the 17,710 oldest
copies: a constant with many theorems, all at the old end of the date order. Page medians of seven
requests; on this machine the unchanged `/search?q=add` took 158 to 209 ms (67 ms idle, above).

| Request | Listed matches | Before | After |
| --- | --- | --- | --- |
| `/search?mentions=Scale.rare` | 1 | 7 to 12 ms | 10 ms |
| `/search?mentions=Real.sin,Real.pi` | 1,405 | 41 ms | 20 ms |
| `/search?mentions=Real.sin` | 4,215 | 531 ms (349 ms with a first fix) | 26 ms |
| `/search?mentions=Real.pi` | 21,075 | 90 ms | 41 ms |
| `/search?mentions=Nat` | 283,810 | 32 to 102 ms | 28 ms |
| `/search?mentions=Scale.old` | 17,710, all old | not measured | 33 ms |
| `/search?q=sum&mentions=Real.pi` | words and a constant | 397 ms | 65 ms |
| `/search?axiom=` an axiom one theorem rests on | 1 | 3,135 ms | 11 ms |
| `/api/v1/theorems?mentions=Nat,Real.pi` | at most 21,075 | 387 ms | 60 ms |

The steps in Postgres, after: counting up to 5,000 matches 0.2 to 89 ms, the walk of 2,000 rows
1 to 13 ms, the newest matches from the GIN index 0.5 to 29 ms, words and a constant 46 ms (one
`BitmapAnd` of `theorems_search` and the constants index). Before, `mentions:Real.sin` read 47,728
rows of the date index in 437 ms, and `sum mentions:Real.pi` checked the constant per word match in
210 ms.

Since then the fallback that read every match when the newest 2,000 did not fill a page is gone:
a page walks at most 20,000 theorems and reads on from where it stopped. At 601,002 theorems a full
walk of 10,000 rows took 151 ms on this machine, so the 20,000-row bound costs about 0.3 s, and a
short page about 0.6 s at worst: it reads the stretch again to find where the walk stopped, after
the count of up to 5,000 matches, whose bitmap scan reads the GIN posting list of every match
before the rows stop it; a constant whose theorems are all older than the newest 20,000 answers with short pages
that read on, never with a read of every match. Refreshing the summary views took 6 s in all
(namespaces 1.8 s, modules 1.6 s). PISA was unreachable for the measurement, so its search is not
in these times.

Batches, measured on 3 Dec 2026 with 120,522 listed theorems (the seed's Mathlib theorems copied
312 times, 508 MB; the shared disk did not hold the 600,600 set as well), a debug build on a machine
other builds were loading (load about 3 on 2 CPUs), warm cache. A batch runs its items one after
the other, so it takes about what the same items take as single calls. A range is three rounds,
each batch timed between runs of the single calls; the other rows are one round:

| Request | Batch | The same items as single calls |
| --- | --- | --- |
| `POST /api/v1/theorems/batch`, 100 listed theorems, every field (615 kB) | 9.1 to 9.8 s | 9.3 to 11.2 s |
| The same with `fields=name,statement` (34 kB) | 91 ms | |
| MCP `get_theorems`, the same 100, concise (95 kB) | 111 ms | |
| `POST /api/v1/theorems/batch`, 100 missing names, `fields=name` | 8.2 to 9.1 s | 9.1 to 9.3 s |
| `POST /api/v1/statements/find/batch`, 50 seeded statements, `limit` 3 | 30.0 s | 28.7 s |

A record with every field runs its own queries (runs, dependencies, the theorems that use it, its
DOI and reviews), about 95 ms here; a batch that does not ask for those fields reads its 100
records in one query. A miss searches near names, about 90 ms each. A statement lookup took
0.34 s for the example of docs/api.md and 0.57 s on average for the 50 seeded statements; that
time, not the batch, is what a statement batch multiplies.

## Running it

```sh
scripts/dev-db.sh          # Postgres 16 on 127.0.0.1:5434, database qed_web
scripts/dev.sh seed        # build, write the development fixtures, serve on 127.0.0.1:8791
```

| Variable | Default | What |
| --- | --- | --- |
| `DATABASE_URL` | `postgres://qed@127.0.0.1:5434/qed_web` | |
| `QED_BASE_URL` | `http://127.0.0.1:8791` | Canonical origin; `https://qed.so` in production, which also turns on production mode |
| `QED_HTTP` | `127.0.0.1:8791` | The public listener |
| `QED_METRICS` | | A second listener for `/metrics` and `/internal/*`; when set, the public listener does not serve them |
| `QED_ENV` | | `production` refuses fixtures and the development log key, logs JSON, trusts `X-Forwarded-For` |
| `QED_SECRET` | | From the 1Password item `qed-app`. The salt for client addresses and the `/internal/*` token are derived from it; production refuses to start without it or `QED_IP_SALT` |
| `QED_IMAGE_WEB`, `QED_IMAGE_WORKER`, `QED_IMAGE_VERIFY` | | The image references `GET /api/v1/version` reports (docs/deployment.md) |
| `QED_ARTIFACTS_BUCKET`, `QED_ARTIFACTS_ENDPOINT`, `QED_ARTIFACTS_REGION` | | The bucket that holds step logs; credentials from `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`. Unset, logs are read from `QED_BLOB_DIR` |
| `QED_PISA_URL` | | The PISA server; unset uses the fake |
| `QED_LOG_KEYS` | | `key_id:hex` of each public key that signs heads |
| `QED_INDEXNOW_KEY`, `QED_INDEXNOW_ENABLED` | | IndexNow key file and pings |
| `QED_INTERNAL_TOKEN` | derived from `QED_SECRET` | Bearer token for `/internal/*` |
| `QED_REDIRECT_HOSTS` | `qed.show,www.qed.show,www.qed.so` | Hosts answered with a 301 to the origin |
| `QED_AI_TRAINING` | | `disallow` adds training crawlers to robots.txt |
| `QED_MCP_REGISTRY_AUTH` | | The line served at `/.well-known/mcp-registry-auth` |
| `QED_IP_SALT` | derived from `QED_SECRET` | Salt for the hashed address stored with a submission |

With `QED_METRICS` set, `/internal/*` and `/metrics` are served only on that listener, which the
ingress does not route.

## Development fixtures

`qed-seed` (`crates/qed-web/src/bin/seed.rs`) fills a local database:

- 385 Mathlib theorems with the names, signatures, docstrings, modules, lines, axioms and constants
  Lean itself reports for Mathlib `0df444a3` (`fixtures/ExtractMathlib.lean` wrote them), verified
  twice: once with four kernels on Lean 4.33.1 and once with six on Lean 4.36.0. The constants Lean
  reports for each type alone (`type_uses`) are recorded as their statement constants; the other
  runs and the pairs have none, as theorems recorded before migration 3080 do.
- Three small projects whose runs were made on this machine with Lean 4.36.0 and its six kernels.
  Their logs are kept verbatim: one passes, one uses `native_decide` (con-leche and con-ron decline
  its axiom; an earlier run had no verdict because nanoda stopped on it), one fails to build.
- The statement and proof files of the `open-math-agents` repository as pending pairs (the
  embedded sample of 240, or all of them with `--pairs FILE` from `fixtures/pairs_extract.py`),
  with the nine runs of QED's prototype verifier as verified pairs.
- A hash-chained log of every run with three heads signed by a published development key.

Every attestation the seed writes has `"fixture": true` and its verifier is "qed-verify
(development fixture)". Pages show a yellow band while any fixture is in the database. The server
refuses to start with `QED_ENV=production` when one is, and the seed refuses to run there or against
a database that is not on this machine.

## Tests

`cargo test --all` runs the unit tests. With `DATABASE_URL` set to a server where the user may create
databases, `crates/qed-web/tests/site.rs` creates a fresh database, seeds it and checks every route
(see [api.md](api.md) and [seo.md](seo.md) for what it covers), then drops it. The browser checks
need a running server:

```sh
python3 -I crates/qed-web/tests/e2e/check_site.py http://127.0.0.1:8791 /tmp/shots node_modules/axe-core/axe.min.js
```
