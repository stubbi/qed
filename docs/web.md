# The site

How `qed-web` is laid out: its addresses, what each page holds, the rules for statuses and
indexing, the design, and how to run it. The REST API is in [api.md](api.md), the MCP server in
[mcp.md](mcp.md), search engines in [seo.md](seo.md).

## Addresses

Every page makes sense on its own for someone who arrives from a search engine: its title names the
thing, and the header leads to Explore. Every page uses the document shell of
[design.md](../design.md): the header with Explore, Connect your agent and Sign in, and the footer
with About, Press and GitHub.

| Address | Page | Indexed |
| --- | --- | --- |
| `/` | Signed out, the proof registry: search, the verified-only count, the copper Milky Way. Signed in, the account's home: its projects and recent runs, the feed in three tabs (Following, New across QED, Your activity, `?feed=` and `?before=`), people to follow and the registry. `POST /follows` follows and unfollows. `/` varies by cookie and is never served from a cache | signed out only |
| `/explore` | Search and browse in one list: fields with counts, status, first verified, orders by date and by use, popular searches, suggestions while typing. `?proofs=all` lists every published proof that matches the query | the page without a query or filter |
| `/t/{project}/{Lean.Name}` | A theorem. `.md` or `Accept: text/markdown` gives Markdown. `{project}` is the internal key of the repository the theorem came from | listed theorems only |
| `/v/{id}` | A verification run, shown like a CI run | no |
| `/v/{id}/steps/{n}/log.txt`, `/v/{id}/attestation.json`, `/v/{id}/events` | A step's output, the attestation, server-sent events while a run is in progress | no |
| `/search?mode=statement` | Asks whether a Lean statement has been proved already. `/search?q=` and the old filters lead to Explore | the empty form only |
| `/{handle}` | A QED account, or a GitHub owner QED attributes verified repositories to: who it is, its numbers, pinned results, activity and recent events. Tabs at `/{handle}/results`, `/projects`, `/certificates`, `/followers` and `/following`; the citation at `cite.bib` and `cite.json`; the newest results at `feed.xml`; `.md` for agents. An owner is unclaimed until the person who signs in as it claims it. A handle that names a page of QED is at `/@{handle}` | the first page of the overview and of the results, projects and certificates tabs, when the profile has verified results |
| `/auth`, `/auth/code`, `/auth/new` | Sign in with GitHub, an email code or a passkey; choose a handle for a new account. `/auth/me` says who is signed in, for the header; `/auth/passkey/*` answers the browser's WebAuthn calls | no |
| `/home` | Leads to `/`, the home's address | no |
| `/d/{id}` | A discussion on a result; `POST /d` starts one from the result's page, `POST /d/{id}` replies | no |
| `/settings` | Signed in: the account's profile (name, biography, affiliation, location, website, ORCID iD), picture, pinned results and handle; passkeys, sessions and access tokens for the CLI and MCP | no |
| `/workspace` | Signed in: write a Lean proof, verify it privately and publish it | no |
| `/{handle}/{project}?release={id}`, `/{handle}/{project}/{name}?release={id}` | A published QED revision, and a theorem's proof connections in it; without `release`, the latest. The old `/r/{id}` and `/r/{id}/theorems/{name}` move here (308); the source stays at `/r/{id}/source.json` | yes |
| `/connect` | How agents and people use QED by machine: the MCP server, the REST API, the CLI, the data exports and witnesses. `/api`, `/cli`, `/data` and `/witness` lead to its sections; an MCP client at `/mcp` gets the server | yes |
| `/about`, `/press` | What QED checks and what it does not; press material | yes |
| `/learn/{course}`, `/learn/{course}/{episode}` | The free Lean course and its episodes, with tasks QED checks; a certificate is claimed at `/learn/{course}/certificate` and shown at `/certificates/{id}` ([learn.md](learn.md)) | the course and released episodes |
| `/data/theorems.jsonl`, `/data/log.jsonl` | Every listed theorem; the attestation chain | |
| `/log/key.pem`, `/log/keys/{file}` | The public keys that sign the chain's heads | |

Addresses of pages QED no longer has answer 404: projects (`/p`), sources (`/s`), the log pages
(`/log`), submissions (`/submit`), the status page (`/status`) and collections (`/c`). Field pages
(`/f/{field}`) lead to Explore with that field chosen.

Lean names are one path segment. Everything but letters, digits, `.`, `_`, `-` and `~` is
percent-encoded, so `Nat.succ_le'` is `/t/mathlib/Nat.succ_le%27`.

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

The page a mathematician lands on from a search. The head holds the owner and repository, the
Lean name as the `h1`, the docstring's first paragraph labelled as the author's, and one line of
evidence: the kernel strip, the status, the date and how many kernels accepted. Then, in order:

1. **Lean statement**, copyable, with **Fork to prove it yourself**. Constants that have their own
   pages are links. One line says QED checked this statement and nothing about its prose.
2. **Kernels**, each with its version and time; **Axioms**, with any beyond the standard three
   explained.
3. **Model reviews**, when there are any, apart from the verdict (ADR 0001).
4. **Uses** and **Used by**; the other constants and related statements are folded.
5. **Discussion**, **Runs** newest first, **Check it yourself** and **Cite** with the badge folded.

The rail holds the record: first verified, last run, DOI, source files, commit, module, licence,
credit, Lean and package revisions, and the verifier, then the JSON and Markdown forms. Below
1000 px it follows the main column.

## The run page

`/v/{id}` reads like a CI run: the result, duration and subject at the top; the ordered steps
(fetch, resolve, build, export, one step per kernel, axiom check, comparator for pairs, seal),
each folded with its status square, duration, exit code and full output. Output has line numbers
that are links (`#step-4-L120`), find, copy and download, and says when QED kept only part of it.
Failed steps open by themselves. While a run is in progress the page follows it through
server-sent events, and pages without JavaScript reload every ten seconds. The rail holds the
hashes, the environment and the sealed attestation; below the steps come the kernels, witness runs
compared step by step, the commands to reproduce the run, and the theorems it produced.

Steps and output are read from the engine's tables when they exist and from the attestation until
then (`qed_core::read::runs`), so the page works on either.

## Design

[design.md](../design.md) is the reference. Every page uses one document shell: a charcoal surface
with warm white ink, IBM Plex Sans for text and JetBrains Mono for Lean and hashes, 4.8% gutters.
The identity is one shape, the square at the end of a proof: the wordmark, the kernel strip
(filled: accepted; outlined: not run; struck: rejected; half filled: declined an axiom; barred: no
verdict), empty states, the favicon, the badge and the Open Graph images.

- One stylesheet (`web/static/site.css`) and one script (`web/static/site.js`): copy buttons, find
  in a log, search as you type, live runs. Every page works without it.
- No inline styles or scripts: the Content-Security-Policy forbids them.
- The home page loads the copper Milky Way as a separate decorative module.
  [ADR 0010](decisions/0010-hero-renderer.md) records this limited exception. Its title, search,
  count and links work without JavaScript.

## Accessibility

WCAG 2.2 AA. Landmarks on every page, one `h1`, a skip link, visible 2 px focus rings, targets of at
least 24 px, labels on every field, errors next to the field and summarised at the top. Scrollable
blocks (code, logs, commands) take keyboard focus. Kernel strips have a text label. The browser
checks in `crates/qed-web/tests/e2e/check_site.py` run axe-core on every page type.

## Performance

Pages are rendered on the server from compile-time checked Askama templates in `web/templates`.
Responses are compressed (Brotli or gzip). Assets have content-hashed names and a year's cache.
The site test fails when the theorem, home, Explore, an Explore search or the Connect page is over
50 kB compressed, or when the theorem lookup stops using an index.

## At millions of theorems

Every list is built so that its cost does not grow with the registry.

- Lists page by keyset: a page continues after the last row's sort key (a name, a date and id, a
  search score and id), never by `OFFSET`. `no_query_pages_by_offset` in
  `crates/qed-core/src/read/mod.rs` fails on an `OFFSET` in any read query.
- Counts come from summary views in `migrations/0103_web_scale.sql` and later migrations: theorems
  per field and registry totals. qed-web
  refreshes them concurrently at start and every `QED_STATS_REFRESH_SECS` (300); an advisory lock
  lets one replica do it. Pages say when they were counted, and `/metrics` exports
  `qed_summary_age_seconds`.
- Pictures of GitHub owners are fetched in the background when a page shows an owner without
  one. Each process fetches at most 300 an hour and runs at most 4 at a time; after a quiet spell,
  up to 30 may start in quick succession (`crates/qed-web/src/avatar/budget.rs`). A fetch over a
  limit is skipped and counted in `qed_avatar_fetches_skipped_total`; a later page read tries
  again.
- Search finds at most 2,000 matches through the GIN index on `theorems.search` and the byte-order
  index on names (`web_theorems_name_c`), ranks only those, and says so when more match.
- `/explore` reads those ranked matches once and counts, filters and orders them in memory. While
  browsing, its counts come from `web_explore_stats` and its list from `web_theorems_listed_new`,
  or, for "Most used" and "Rising", from the indexes of `web_usage_stats` and then each theorem by
  name. `web_usage_stats` reads every listed declaration's uses, so it is refreshed hourly.
- Popular searches on `/explore` are counted once per visitor and day as a salted hash
  (design.md, "Popular searches"), and deleted after 8 days.
- A query is read by `read::query` (design.md, "Queries"): stems, Mathlib tokens for symbols and
  words, quoted phrases and left-out words, all as one `to_tsquery` expression on the same GIN
  index. A query that matches nothing is tried once more with misspelt words corrected through a
  trigram (GiST) index on `web_search_words`, the vocabulary of names, titles and docstrings, which
  is refreshed hourly with `web_usage_stats`. The use count adds `0.15 × ln(1 + uses)` to a
  match's score.
- `GET /api/v1/suggest` serves the suggestions under the search fields (design.md,
  "Suggestions"). A word is completed from a range of `web_search_words`; after other words, from
  the words of at most 500 theorems that match them. Names come from at most 300 rows of each of
  `web_theorems_name_lower` (a prefix in any letter case), the 20,000 most used names, and the
  name words of the search index. At 400,000 theorems it answers in 1 to 40 ms.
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

## Running it

```sh
scripts/dev-db.sh          # Postgres 16 on 127.0.0.1:5434, database qed_web
scripts/dev.sh seed        # build, write the development fixtures, serve on 127.0.0.1:8791
```

| Variable | Default | What |
| --- | --- | --- |
| `DATABASE_URL` | `postgres://qed@127.0.0.1:5434/qed_web` | |
| `QED_BASE_URL` | `http://127.0.0.1:8791` | Canonical origin; `https://qedsquare.com` in production, which also turns on production mode |
| `QED_PRESS_EMAIL` | | Public press contact address shown on /press; if unset, the page links to the issue tracker |
| `QED_HTTP` | `127.0.0.1:8791` | The public listener |
| `QED_METRICS` | | A second listener for `/metrics` and `/internal/*`; when set, the public listener does not serve them |
| `QED_ENV` | | `production` refuses fixtures and the development log key, logs JSON, trusts `X-Forwarded-For` |
| `QED_SECRET` | | From the 1Password item `qed-app`. The salt for client addresses and the `/internal/*` token are derived from it; production refuses to start without it or `QED_IP_SALT` |
| `QED_IMAGE_WEB`, `QED_IMAGE_WORKER`, `QED_IMAGE_VERIFY` | | The image references `GET /api/v1/version` reports (docs/deployment.md) |
| `QED_ARTIFACTS_BUCKET`, `QED_ARTIFACTS_ENDPOINT`, `QED_ARTIFACTS_REGION` | | The bucket that holds step logs; credentials from `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`. Unset, logs are read from `QED_BLOB_DIR` |
| `QED_PISA_URL` | | The PISA server; unset uses the fake |
| `QED_LOG_KEYS` | | `key_id:hex` of each public key that signs heads |
| `QED_INDEXNOW_KEY` | derived from `QED_SECRET` | The IndexNow key, served at `/{key}.txt` |
| `QED_INDEXNOW_ENABLED` | off | Send public theorem pages whose status or visibility changed to IndexNow (docs/seo.md) |
| `QED_INDEXNOW_ENDPOINT` | `https://api.indexnow.org/IndexNow` | Where submissions go; tests use a fake |
| `QED_INTERNAL_TOKEN` | derived from `QED_SECRET` | Bearer token for `/internal/*` |
| `QED_REDIRECT_HOSTS` | All QED public hosts, listed in `config.rs` | Aliases answered with HTTP 308 to the origin; the canonical host is excluded. Legacy `qed.so` API and MCP routes remain direct |
| `QED_AI_TRAINING` | | `disallow` adds training crawlers to robots.txt |
| `QED_MCP_REGISTRY_AUTH` | | The line served at `/.well-known/mcp-registry-auth` |
| `QED_IP_SALT` | derived from `QED_SECRET` | Salt for the hashed address stored with a submission |
| `QED_EXPORT_CHECKS` | none (off) | Environments in which the site takes checks of submitted exports (docs/operations.md, ADR 0056) |
| `QED_EXPORT_UPLOADS` | `2` | Uploads of exports one site process streams at once (1 to 16). Each may hold about 20 MiB (a line, its parsed values, and the export as the blob store sends it), so raise it only with the pod's memory: 2 fit the 256 MiB of today. An account streams at most one less than this, whatever its `export_uploads_at_once`, so one account never fills a pod; raise both for the throughput benchmark's account on larger web pods |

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

### Native workspace and published revisions

Run the native release smoke against the held verifier before browser qualification.
Use its author account and the verified draft and release IDs, plus one theorem and
a published collection containing that revision. The browser check reads existing
records after sign-in. Use the QED web application's configured browser origin.
For a local loopback server configured for HTTP, pass `--allow-http-loopback`.
The output directory must be private to the tester.

```sh
QED_SHOTS=$(mktemp -d)
python3 -I crates/qed-web/tests/e2e/check_site.py "$QED_BASE_URL" "$QED_SHOTS" \
  node_modules/axe-core/axe.min.js --quick --native-only \
  --token-file "$QED_AUTHOR_TOKEN_FILE" --draft "$QED_DRAFT_ID" \
  --release "$QED_RELEASE_ID" --theorem "$QED_THEOREM_NAME" \
  --collection "$QED_COLLECTION_PATH"
```

`QED_COLLECTION_PATH` is the path from the public collection link, for example
`/c/researcher/proofs/v1.0`. The check visits the workspace, private draft, public
revision, theorem connections, collection form and collection release at 390 and
1280 px in both themes.

### Public production

After the public route is available, take `QED_RELEASE_ID` from the output
of a successful native publication smoke on that cluster.

```sh
QED_SHOTS=$(mktemp -d)
python3 -I crates/qed-web/tests/e2e/check_site.py https://qedsquare.com "$QED_SHOTS" \
  node_modules/axe-core/axe.min.js --production --release "$QED_RELEASE_ID"
```

The script uses the public release API to find a listed theorem in that
exact revision. Use the current release of its project so public search
can find it. Pass `--theorem` to select a particular listed name. It
visits that revision, its theorem connections and a public log entry, along with the
public indices, search, sign-in and documentation pages at 390 and 1280 px in
both themes. Every page must return its expected HTTP status without
a redirect and pass the layout, focus and axe checks. Search must link
to the selected theorem in that exact revision. The run uses no
account credentials and writes screenshots to `QED_SHOTS`.

On macOS, pass the installed Chrome binary with
`--chrome-executable '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'`.
The Linux default is `/usr/bin/google-chrome`.
