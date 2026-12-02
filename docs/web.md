# The site

How `qed-web` is laid out: its addresses, what each page holds, the rules for statuses and
indexing, the design, and how to run it. The REST API is in [api.md](api.md), the MCP server in
[mcp.md](mcp.md), search engines in [seo.md](seo.md).

## Addresses

Every page makes sense on its own for someone who arrives from a search engine: its title names the
thing, breadcrumbs say where it sits, and it links back to search.

| Address | Page | Indexed |
| --- | --- | --- |
| `/` | Search first, what QED is in one paragraph, counts from the database, recently verified theorems, fields, sources | yes |
| `/t/{project}/{Lean.Name}` | A theorem. `.md` or `Accept: text/markdown` gives markdown | listed theorems only |
| `/p`, `/p/{project}` | Projects; one project with its namespaces and theorems by name (`?ns=`, `?after=`) | yes; `?after=` pages no |
| `/p/{project}/b/{commit}` | One build of a project and its runs | no |
| `/p/{project}/feed.xml` | Atom feed of the project's verifications | |
| `/s`, `/s/{source}` | Sources, and one source with its candidates by state | yes; a source with no listed theorem no |
| `/f`, `/f/{field}` | Fields; mathematics by area from module paths, physics, computer science | yes; an empty field no |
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
   how many kernels accepted, and a link to the run.
3. The exact Lean statement, copyable. Constants that have their own pages are links.
4. One line that QED checked this Lean statement and nothing about its informal meaning.
5. The author's docstring, labelled.
6. Kernel verdicts with versions and times; axioms, with any beyond the standard three explained.
7. Verification runs, newest first, like a commit's checks: result, kernels, date, environment, log
   entry. A run whose statement differed from today's says so.
8. Proof source at the verified commit; "Uses" (listed theorems first); "Used by"; related
   statements.
9. Check it yourself: commands that need only Lean's tools, ending with the attestation's hash.
10. Citation (BibTeX and plain text) and the badge.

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

## Running it

```sh
scripts/dev-db.sh          # Postgres 16 on 127.0.0.1:5434, database qed_web
scripts/dev.sh seed        # build, write the development fixtures, serve on 127.0.0.1:8791
```

| Variable | Default | What |
| --- | --- | --- |
| `DATABASE_URL` | `postgres://qed@127.0.0.1:5434/qed_web` | |
| `QED_ORIGIN` | `http://127.0.0.1:8791` | Canonical origin; `https://qed.so` in production |
| `QED_BIND` | `127.0.0.1:8791` | |
| `QED_ENV` | | `production` refuses fixtures, logs JSON, trusts `X-Forwarded-For` |
| `QED_PISA_URL` | | The PISA server; unset uses the fake |
| `QED_LOG_KEYS` | | `key_id:hex` of each public key that signs heads |
| `QED_INDEXNOW_KEY`, `QED_INDEXNOW_ENABLED` | | IndexNow key file and pings |
| `QED_INTERNAL_TOKEN` | | Bearer token for `/internal/*` |
| `QED_REDIRECT_HOSTS` | `qed.show,www.qed.show,www.qed.so` | Hosts answered with a 301 to the origin |
| `QED_AI_TRAINING` | | `disallow` adds training crawlers to robots.txt |
| `QED_MCP_REGISTRY_AUTH` | | The line served at `/.well-known/mcp-registry-auth` |
| `QED_IP_SALT` | | Salt for the hashed address stored with a submission |

The ingress must not route `/internal/*` or `/metrics`.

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
