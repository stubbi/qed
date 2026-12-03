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
| `/t/{project}/{Lean.Name}` | A theorem. `.md` or `Accept: text/markdown` gives markdown. A renamed theorem answers 301 to its new name | listed theorems only |
| `/t/{project}/{Lean.Name}?statement={sha256}` | An earlier statement of the theorem, at its version address | no |
| `/p`, `/p/{project}` | Projects; one project with its namespaces, modules and theorems by name. `?ns=Nat.Prime` or `?module=Mathlib.Data.Nat` narrows it, `?status=` filters, `?from=` jumps to a name, `?after=` continues | the project, a namespace and a module yes; `?status=`, `?from=`, `?after=` and module groups no |
| `/p/{project}/b/{commit}` | One build of a project and its runs | no |
| `/p/{project}/feed.xml` | Atom feed of the project's verifications | |
| `/s`, `/s/{source}` | Sources, and one source with its candidates by state | yes; a source with no listed theorem no |
| `/f`, `/f/{field}` | Fields; mathematics by area from module paths, physics, computer science, newest first (`?after=` continues) | the first page of a field with theorems |
| `/search` | Search by name or words; `?mode=statement` asks whether a statement has been proved already | the empty form only |
| `/v/{id}` | A verification run, shown like a CI run | no |
| `/v/{id}/steps/{n}/log.txt`, `/v/{id}/attestation.json`, `/v/{id}/events` | A step's log, the attestation, server-sent events while a run is in progress | no |
| `/log`, `/log/{seq}` | The log with its signed head and how to check it; one entry | `/log` yes, entries no |
| `/log/key.pem` | The public keys that sign heads | |
| `/submit`, `/submit/{id}` | Submit a repository at a commit, or a challenge and a solution; a submission's status | form yes, status no |
| `/about`, `/api`, `/mcp`, `/data`, `/witness` | What QED checks and what it does not; the API; the MCP server (MCP clients get the server at the same address); the export; how to run a witness | yes |
| `/status` | Queue, workers, PISA and the log, read live | no |

Lean names are one path segment. Everything but letters, digits, `.`, `_`, `-` and `~` is
percent-encoded, so `Nat.succ_le'` is `/t/mathlib/Nat.succ_le%27`.

## Renames and earlier statements

Libraries rename lemmas, keep the old name as a deprecated alias for a while, delete it, and
sometimes use the name again for another statement. A link to a theorem keeps working through all
of that. Everything here is derived from recorded runs; no verdict, declaration or attestation is
edited (`qed_core::db::renames`, `qed_core::read::versions`).

- **Deprecation.** The export step reads each declaration's `deprecated` attribute: the replacement
  name and the `since` text (docs/verification.md, "Exports"). The page says "Deprecated in
  {project} since `{since}`. The project names {replacement} instead.", labelled as the project's
  own attribute. It links
  the replacement when QED lists it in the same project, says so when QED lists no theorem of that
  name, and says when the replacement states something else. Search ranks a deprecated theorem one
  pin class lower, and asking for its exact name also brings in its replacement, which ranks above
  it; statement lookups put deprecated theorems after the others. The attribute is metadata about
  the source. It decides no status, no listing and no rename.
- **Renames.** A public passing run renames a listed public theorem when three things hold: the
  run no longer declares it, the run's fetch step found that its commit descends from the commit
  the theorem rests on (`git merge-base --is-ancestor`, sealed in the step's outputs), and exactly
  one theorem of the run has the same type hash. The worker then records a rename
  (`theorem_renames`) and the old theorem's status becomes `renamed`. Candidate times, tag names
  and dates never decide which commit is newer; without the ancestry evidence there is no rename.
  The old address then answers 301 to the new one (pages, `.md` and the REST API) with
  `Cache-Control: public, max-age=3600`, because a later run may list the old name again and end
  the redirect. A badge for the old name shows the new name's status. The redirect follows the type
  the old name had along renames: through later renames with that type, and past a name that was
  reused for another statement, to the listed theorem a rename carried the type to. Only renames
  count: a theorem with the same type under another name, without a rename to it, is not followed.
  When no later rename carries the type to a listed theorem, the old address answers 302 to the
  version address of its last statement, the REST API and MCP answer that record, and the badge
  shows its status; a redirect never leads to another type. The version page and record of a
  statement a name had before a rename say where the rename took it, even after the name is used
  again, and the DOI of that statement follows it there while that theorem states it. The
  new name's page says "Formerly {old name}" once per old name, with what the old address does now
  and a link to the old record when the statements differ. A
  renamed theorem is not listed, so it is in no list, search result, feed, count or sitemap. A
  re-check of the older commit does not list the old name again. A failed re-check that takes the
  renaming run back takes its renames back too: the old theorem goes back to the run of its own last
  declaration. A theorem deleted with no successor, or with two, stays listed at the commit that
  had it.
- **Earlier statements.** A statement the name had in a passing public run of its own project, which
  the listing rule listed there (verified or conditional, `declarations.listing`) and which no later
  failed run of the same subject in the same environment took back, keeps a version address:
  `/t/{project}/{name}?statement={statement_sha256}`. The current page lists the newest ten earlier
  statements with each one's status and run date, and says when there are more; the version page
  says which commit and status it shows and links the current record (or the new name after a
  rename). A version page is `noindex, follow`, with its own address as canonical and the site's
  preview image; the current statement's version address answers 302 to the theorem's own address.
  The REST API and MCP take the same `statement`.
- **DOIs.** A DOI names a statement (ADR 0002). While the theorem states it, the DOI resolves to the
  theorem's address; after a rename, to the new name while that name states it; otherwise to the
  statement's version address ([dois.md](dois.md)).
- **For mirrors.** `GET /api/v1/renames`, the MCP tool `list_renames` and `/data/renames.jsonl`
  list every rename from a public run in log order, with both names, both commits, its log
  position, whether a later failed re-check took it back (`taken_back`) and whether it is the rename
  the old address follows now (`redirects`). A cursor names one rename by its log position and id,
  so a mirror that pages never skips a row; `resume_cursor`, passed later as `cursor`, returns only
  newer ones.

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

## The theorem page

The page a mathematician lands on from a search. In order:

1. Breadcrumbs, the Lean name as the `h1`, the author's title or the first sentence of the docstring,
   labelled as the author's.
2. The six squares of the kernel strip with one sentence: verified (or conditional) on a date,
   how many kernels accepted, and a link to the run. Below it, when they apply: the project's
   deprecation of the name, the names it had before, and its earlier statements (see "Renames and
   earlier statements").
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
for a name search and 22 s for a statement lookup. Refreshing the summary views took 6 s in all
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
  twice: once with four kernels on Lean 4.33.1 and once with six on Lean 4.36.0.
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
