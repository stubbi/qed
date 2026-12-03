# Round 1, people in a browser (pass 2): stubbi/qed PR #30 at 60bb558

Reviewer: fresh agent, lens "people in a browser", prefix UX, 2 Dec 2026. Head checked with
`git fetch origin`: `origin/integration` is still `60bb5581bb17`. Verdict: not clean
(4 High, 5 Medium, 9 Low).

## Method

- Scratch worktree at 60bb558; `cargo build --locked -p qed-web -p qed-worker` in the shared target
  (binaries copied and stripped for disk); Postgres 16 on 127.0.0.1:55473; site on 127.0.0.1:8437.
- Seeded with the engine, not with fixtures: `qed-worker migrate`; `submit-project --local` for
  the demo project (`/home/claude/qed-tools/projects/demo` at 7c1b8a1), a private copy
  (`hidden-lab`, project and candidate set private), an edge-case project I wrote (a 199-character
  theorem name in an 8-level namespace, `Edge.ε_lt_δ₁_even`, `Edge.αβγ_le_δ` conditional on an
  axiom with a 100-character name, `Edge.«théorème de l'addition»`) and a project that does not
  build; the corpus's good pair queued in the engine's format on v4.36.0 and v4.33.1; `drain` with
  the local executor (bubblewrap); `sign-head`; `verify-log` ("10 entries; every link and every
  stored attestation checks"). Submission rows point at the local candidates so their pages follow
  real runs; one more submission was sent through the form.
- Chrome headless (`/usr/bin/google-chrome`) through Playwright: 48 routes at 390 px (mobile, touch)
  and 1280 px, light and dark; axe-core 4.14.1 (wcag2a/aa, 21a/aa, 22aa, best-practice) on every
  route in light and on 16 routes in dark; Tab walks; `Accessibility.getFullAXTree`; live runs
  followed in a 390 px page and over the raw event stream; cold loads with Slow 3G and 3G and 4x
  CPU; the theorem page's and the log page's check commands run as a reader would; a witness run
  made with `qed-verify witness` and posted.
- Screenshots that show a finding are in `/tmp/ux-pr30/shots`; the others were deleted.

What passed: axe found no violation on any page in either theme (pass 1's `region` and
`empty-table-header` are gone). Focus is visible on every stop (2 px solid outline), the skip link
comes first, closed step logs keep their lines out of the tab order, no traps. Every page is
complete without JavaScript. Pages are 4 to 11 kB of brotli HTML, one 7 kB stylesheet, one 2.5 kB
script; first contentful paint 4.5 to 4.8 s on Slow 3G and 1.5 to 1.8 s on 3G at 4x CPU, of
which 141 kB are five fonts (`font-display: swap`). No page except the two in UX-5 is wider than
390 px. The conditional theorem page, its citation and its badge now say "conditional" with the
date; author titles are labelled; 404s suggest nearby names; unknown namespaces answer 404. The
private project, its theorems, runs and submission answer 404; its log entry says "Private run".
The record check on the theorem page prints the attestation hash it promises, and its Lean
commands (`lake build Demo.Basic`, `#print axioms`, `lake env leanchecker Demo.Basic`) succeed.

## High

**UX-1. Every statement is shown without notation, and "Already proved?" misses statements QED
verified word for word.** `deploy/lean/qed-export/QedExport.lean.in:86` imports with
`importModules (mods.map …) {}`, so environment extensions are not loaded and `describe`'s
`Meta.ppExpr` (line 52) has no unexpanders. Every `type_text` the engine stores reads like
`∀ (a b : Nat), Eq (instHAdd.hAdd a b) (instHAdd.hAdd b a)` instead of `a + b = b + a`;
`Exists fun n => GT.gt n 5` instead of `∃ n, n > 5`; `List.instMembership.mem l x` (arguments
reversed) instead of `x ∈ l`. That text is the "Lean statement" on theorem pages, list rows,
search results, the API and MCP `statement`, feeds and preview images. A mathematician cannot read
the claim in one read. Evidence:
- `psql … -c "select name, type_text from declarations"`: all 14 public statements are in this
  form (for example `Demo.add_comm'  ::  ∀ (a b : Nat), Eq (instHAdd.hAdd a b) (instHAdd.hAdd b a)`).
- `lake env lean Check.lean` with `#check @Demo.uses_axiom` prints `∃ n, n > 5`; QED's page shows
  `Exists fun n => GT.gt n 5`.
- Same Lean 4.36.0, a 10-line `lean --run` script: `importModules #[Init] {}` prints
  `∀ (n m : Nat), Eq (instHAdd.hAdd n m) (instHAdd.hAdd m n)` for `Nat.add_comm`; with
  `enableInitializersExecution` and `(loadExts := true)` it prints `∀ (n m : Nat), n + m = m + n`.
- `POST /api/v1/statements/find {"statement":"theorem t (a b : Nat) : a + b = b + a"}`: "No
  match. QED compared the statement as text, so this does not mean it is unproved.", although
  `Demo.add_comm'` states exactly that. `theorem t (n : Nat) : n * 1 = n` and
  `theorem t (p : Prop) : p ∨ ¬p`: also "No match". Only the delaborated text
  `∀ (a b : Nat), Eq (instHAdd.hAdd a b) (instHAdd.hAdd b a)` answers "Probably".
- Screenshots: `shots/theorem_390_light.jpg`, `shots/theorem_1280_dark.jpg`,
  `shots/statement-exact_390_light.jpg` (answer "No match" above the identical theorem at score
  0.52), `shots/statement-exact_1280_dark.jpg`.

Fix: in `describe`, call `enableInitializersExecution` and import with `(loadExts := true)` (it
already runs inside the sandbox, which the file's header says may run code), and add a test that
`Nat.add_comm`'s described type is `∀ (n m : Nat), n + m = m + n`. Re-describe stored
declarations, or normalise both sides of the text match until they are.

**UX-2. A verified pair theorem has an empty statement.** `/t/corpus/QED.Statement.main` shows
"Lean statement: `theorem QED.Statement.main :`" and nothing else; the API record has
`"statement":"theorem QED.Statement.main : "`; the home page row and the preview image show no
statement. The pair runs record one declaration, `QED.solution`, with `type_text` of length 0
(`select … length(d.type_text) … where v.kind='pair'` → `QED.solution|theorem|0|QedSubmission`),
and the theorem's module is given as `QedSubmission` although the statement is in `QedStatement`.
AGENTS.md: "The Lean statement is the claim. QED shows exactly what Lean checked." Every
catalogue pair the worker ingests will be listed like this. Screenshots:
`shots/theorem-pair_1280_light.jpg`, `shots/theorem-pair_390_dark.jpg`, `shots/og-pair_1200.png`.
Fix: describe the target in the challenge export (with UX-1's printer) and store it as the pair
theorem's statement and module; refuse to list a theorem whose statement text is empty.

**UX-3. Following a run live: the page says "The run has finished" while it is still running, and
steps that start later never appear.** `crates/qed-web/src/pages/run.rs:590-600` sends `done`
when no step row is `running` or `queued`. Between steps, and for the seconds between `seal` and
recording, every row is done while the run is not. `web/static/site.js:91` (`if (!li) return;`)
drops updates for steps that were not on the page when it loaded, and nothing updates the header
strip. Evidence (`shots/live-run-sse-vs-db.log`, the event stream beside `runs.state`, one
second apart):
```
22:01:41.307 SSE event: done
22:01:41.311 SSE data: {"result":"running","steps":[…]}
22:01:41.647 DB running steps=0:done,…,7:done,8:running
22:01:51.181 DB running steps=0:done,…,10:done,11:done
22:01:55.515 DB finished …
```
In a 390 px page (`shots/live-run-follow-edge.log`): the page showed steps 1 and 2 only, then said
"The run has finished. Reload the page for its result and logs." at 21:44:59; after the reload
it still read "Running, 4 of 4 steps passed … Log entry not logged". With all steps done for about
4 s of every 5 s poll before sealing, most runs announce the end early, and the screen-reader
live region says so too. Fix: end the stream on `runs.state <> 'running'` (or the sealed
verification), not on step states; render queued steps from the pipeline plan, or insert new
`<li>`s from the event; update the strip; on `done`, load the result in place.

**UX-4. Searching by words misses the words of docstrings and statements.** The engine writes
`theorems.search` as the name (`'simple'`) plus the docstring's first paragraph through the
`'english'` stemmer (`crates/qed-core/src/db/record.rs:395-396`), and no statement. The site
queries with `to_tsquery('simple', …)` (`crates/qed-core/src/read/search.rs:232`) and documents
`SEARCH_VECTOR_SQL` (`search.rs:85-90`: name, title, docstring and statement, all `'simple'`) as
what "the engine (and the seed tool) should index"; only the seed tool does. A word matches only
when its English stem equals the word. Evidence: `/api/v1/theorems?q=commutative`,
`q=Addition`, `q=reversed`, `q=Doubling`, `q=adds`, `q=Appending`: total 0, although each word is
in a listed theorem's docstring; the stored vector of `Demo.add_comm'` is
`'add':2A 'addit':4B 'comm':3A 'commut':9B 'demo':1A 'natur':6B 'number':7B`. The home page's own
example fails the same way: `select to_tsvector('english','There are infinitely many primes.') @@
to_tsquery('simple','infinitely & many & primes')` → `f` (`'infinit' 'mani' 'prime'`). The search
page says it matches "words in statements and docstrings". Fix: have the engine build the vector
with `SEARCH_VECTOR_SQL` (or one shared function) and a test that a stored engine record is found
by a docstring word and a statement word.

## Medium

**UX-5. Long Lean names and namespaces make 390 px pages wider than the screen.** The last
breadcrumb is a flex item that cannot shrink below its unbroken text (`web/static/site.css:117-121`:
`.crumbs ol { display: flex; flex-wrap: wrap }`, no `min-width: 0` or `overflow-wrap: anywhere`),
and the project page's "Theorems in namespace …" heading does not break either. On a phone the
page zooms out to fit. Evidence: the 199-character theorem page has a layout viewport of 1,560 px at
390 px (`innerWidth 1560, scrollWidth 1860`) and scrolls 630 px sideways at 1280 px; replacing the
breadcrumb text on a normal theorem page with the 61-character Mathlib name
`CategoryTheory.Limits.IsLimit.conePointUniqueUpToIso_hom_comp` widens the 390 px page to 459 px
(48 characters still fit). `/p/local-edge-…?ns=Edge.Algebra.Order.Lattice.Complete.Supremum.Distributive.Infinite.Frame`:
layout viewport 750 px, from the `h2`. WCAG 1.4.10 (AA). Screenshots:
`shots/theorem-long_390_light.jpg`, `…_390_dark.jpg`, `…_1280_light.jpg`, `…_1280_dark.jpg`,
`shots/project-ns_390_light.jpg`, `shots/project-ns_390_dark.jpg`,
`shots/project-ns-overflow_390_light.jpg`. Fix: `.crumbs li { min-width: 0; overflow-wrap:
anywhere }`, and the `<wbr>` name markup or `overflow-wrap: anywhere` in headings that hold a
name; add a 390 px test with a 100-character name.

**UX-6. The queue position is never shown, to people or agents.** `queue_position`
(`crates/qed-core/src/read/submissions.rs:77-89`) looks for `payload->>'candidate_id'`, but since
the integration's submission fix jobs carry `{"candidate": …}`. A form submission
(`/submit/3898b2a2-…`) shows "Waiting" with no "It is number N in the queue", and
`GET /api/v1/submissions/3898b2a2-…` returns `"queue_position":null` while its job is queued
(`jobs.payload = {"via": "web", "candidate": "2813b131-…"}`). Screenshot:
`shots/submitted-queued_390_light.jpg`. Fix: match `payload->>'candidate'`; add a test that a
queued submission has a position.

**UX-7. The submission page hides the theorems a run checked but did not list.** After the demo
passed, `/submit/…a1` says "The theorems it checked are listed below" and lists six; `Demo.todo`
(uses `sorry`) is not mentioned. The API's `not_listed` has it with status `incomplete`
(`crates/qed-web/src/pages/submit.rs` filters `listed` to `LISTED` and drops the rest). A
submitter whose theorem was left out is not told which or why. Fix: a "Checked, not listed"
list with each status and its reason (uses `sorry`, rejected, …), linking the unlisted page.

**UX-8. The witness flow cannot be completed from the site.** `/witness` says "Anyone can be one"
and asks for `--env env.json --spec spec.json`, but QED offers neither file
(`/api/v1/verifications/{id}/files/spec.json` and `env.json` → 404; the run page has no download
for them). It then says "Keys are registered by QED's operators for now" without saying how to ask.
Posting a correctly signed run with a new key answers
`{"code":"unknown_witness", …, "next":"Register the witness's public key first; /witness says how."}`,
which points back to the page that does not say how. After I registered the key with
`qed-worker register-witness`, the same file was accepted and the run page showed the comparison
(`shots/witness-section_390_light.png`), so the rest works. Fix: serve the spec and the
environment reference for each run (or a `qed-verify witness run --from <run url>`), and give the
registration path (an issue template or address) on `/witness` and in the error's `next`.

**UX-9. Theorems whose names need «» escaping are dropped without a trace.** The edge project's
`Edge.«théorème de l'addition»` built and is in the export (`grep -n addition` on the stored
export blob: `{"in":8511,"str":{"pre":387,"str":"théorème de l'addition"}}`), but the run recorded
5 declarations, not 6; no page, list, log or submission mentions it. Likely cause: `describe`
prints `toString n` (escaped, `QedExport.lean.in:64`), and `analysis::list`
(`crates/qed-verify/src/analysis.rs:380`) skips any described name that `export.index_of` does
not find. Lean needs «» for accented Latin letters and spaces, so names such as
`«Poincaré…»` are affected. Fix: compare names by components (or print `n.toString (escape :=
false)`), and record a described name that matches no export constant as a fault, not a skip.

## Low

**UX-10. Code is set with programming ligatures.** JetBrains Mono's default `calt` draws `=>` as
`⇒`, `>=` as one glyph, `!=` as `≠`-like: the statement reads `Exists fun n ⇒ GT.gt n 5`
(`shots/statement-ligature_1280_light.png`; probe widths of `=>`, `==`, `ab` are identical, so
the glyphs are joined). `⇒` is not Lean syntax for `fun`. "Definitions it uses" (`pre.wrapcode`)
falls back to the generic `monospace` family instead. Fix: `font-variant-ligatures: none` on
code, and `var(--mono)` for `pre.wrapcode`.

**UX-11. The log page's signature check reads the wrong key when `/log/key.pem` holds more than
one.** Running the "Check the log yourself" commands on this server prints
`Signature Verification Failure`: `key.pem` lists `dev-fixture-1` first and openssl reads only the
first PEM block. A production server does not add the development key, so with a single signing
key the check passes; it fails on any other deployment and after the first key rotation. Fix: a per-key URL (`/log/keys/{key_id}.pem`) as the head's `public_key_url`, used in
the commands.

**UX-12. A failed build's reason is the last log line.** `/submit/…a3` and the run page say
"build:project: the project does not build: error: build failed"; the log's useful line is
`error: Broken.lean:1:46: Type mismatch`. The step id `build:project` is shown raw. Fix: take the
first `error:` line with a file position; say "The build failed" in words.

**UX-13. Undersized targets next to other targets.** "Run a witness" (87×22, beside the `h2` on
every run page), "PEM" (27×18 on `/log` at 1280), the module link in "Module Edge.Basic, namespace
…" (78×18 at 390). WCAG 2.5.8. Fix: `min-height: 24px` (`display: inline-block`) on `.aside` and
those links.

**UX-14. The theorem name's accessible name has spaces.** The `<wbr>` markup gives the `h1` and
the article the name `Demo. uses_ axiom` in Chrome's accessibility tree (copying the text gives
`Demo.uses_axiom`). Fix: `aria-label` with the plain name on the `h1`, or soft breaks by CSS.

**UX-15. Run page wording that is not true.** Without JavaScript a running run says "The marks
below follow it" (`web/templates/run.html`), and they do not. Skipped steps show "CPU 0.0 s, peak
memory 0 MB" (`/v/55e5894d-…`). Fix: say "Reload to see progress" in the server text and let the
script replace it; leave out resources for skipped steps.

**UX-16. Pass 1 findings that still hold.** UX-22: a pair's "Check it yourself" and "Reproduce
this run" give placeholders (`git clone --filter=blob:none <repository>`, `lake env lean <proof
file>`) and `lake exe cache get` for a project without Mathlib. UX-25: raw ISO times in step
"Started" (`2026-12-02T20:45:34+00:00`) and witness "Posted" (`2026-12-02T21:04:46.435005+00:00`).
UX-27: `/search` with no query shows only the form. New beside them: the unknown-namespace 404
says "These are the closest names in the project." and lists none.

**UX-17. Preview images cut long names mid-word without an ellipsis**
(`shots/og-long_1200.png`: "…_of_the_appe"). Fix: end with "…".

**UX-18. The commit field's browser message is "Please match the requested format."** The server
message ("The commit must be a full hash of 40 hexadecimal digits … Branch and tag names are not
accepted") is never seen because the `pattern` blocks the post. Fix: a `title` with that sentence,
or drop `pattern` and rely on the server's message.

## Pass 1 findings at this head

| Pass 1 | Now |
| --- | --- |
| UX-1 name search past 2,000 rows | Not re-tested at scale; the name-index path is in `search.rs` |
| UX-2 newest by last run | Fixed: home lists by first verification (re-verified demo stays below newer projects) |
| UX-3 pair definitions | Partly: "Definitions it uses" exists; pair statements are empty (UX-2 here) |
| UX-4 conditional page contradicts itself | Fixed |
| UX-5 citation and badge drop "conditional" | Fixed |
| UX-6 author titles unlabelled | Fixed ("(the author's title)") |
| UX-7 project filters off screen | Fixed (`#theorems`) |
| UX-8 project empty states, unknown ns 200 | Fixed (404); see UX-16 for the empty suggestion list |
| UX-9 following a run | Partly: live region, no timed refresh, submission links the run; new bug UX-3 |
| UX-10 log line numbers tab stops | Fixed (`tabindex="-1"`) |
| UX-11 results region re-announced | Fixed (count only) |
| UX-12 email collected | Fixed (removed) |
| UX-13 log check stops at 1,000 | Fixed (one pass over `/data/log.jsonl`; prints "every entry hash matches") |
| UX-14 unlisted h1 small | Fixed (30 px) |
| UX-15 square beside failures | Fixed |
| UX-16 "20 more constants" | Fixed (listed in a disclosure) |
| UX-17 accessibility details | Fixed: copy buttons named, separators silent, empty header named, hints tied, focus to error box |
| UX-18 theorem 404 | Fixed (closest names) |
| UX-20 "not run" contrast | Fixed (`--ink-3`, about 5.6:1) |
| UX-21 witness 503 | Changed: refused as `unknown_witness` with no way to register (UX-8 here) |
| UX-22, UX-25, UX-27 | Still hold (UX-16 here) |
| UX-19, UX-24, UX-26 | Not re-checked; logs scroll in their own box at 390 px |
| AX-1 to AX-10 | Agent lens; not re-checked here |

## Not checked

- A screen reader itself (no VoiceOver or NVDA here); the accessibility tree stood in.
- Rekor commands on `/log` (the worker used the in-memory Rekor fake; log index 0).
- A real fetch from GitHub through the site's submission (the form's job was marked done by hand
  to keep the worker offline); the Kubernetes executor.
- Search at Mathlib scale; "More contrast" and forced colours.
- Physical devices and real 3G; the throttled numbers are Chrome emulation.

## Commands and results

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse origin/integration` | `60bb5581bb17…`, unchanged |
| `cargo build --locked -p qed-web -p qed-worker` (shared target) | built in 2 min 40 s |
| `qed-worker migrate` | `migrated` |
| `qed-worker submit-project --source-id local --repo … --commit … --environment v4.36.0-core --local` ×4; pair candidates and jobs by SQL; `drain` | demo pass, private copy pass, edge pass, broken fail, pair v4.36.0 pass, pair v4.33.1 pass |
| `qed-worker sign-head`; `verify-log` | head at 6 already signed; "every link and every stored attestation checks; signature valid, in the chain: true" |
| `python3 -I tools/shoot.py … routes.json` (48 routes × 390/1280 × light/dark, axe in light) | axe: 0 violations; widening at 390: theorem-long, project-ns (UX-5); undersized clashing targets (UX-13) |
| same, 16 routes, dark, axe | 0 violations |
| `tools/keys.py` on theorem and run pages | focus visible at every stop; order follows the page; closed logs skipped; open log: find, copy, download, log |
| `tools/ax.py` (`Accessibility.getFullAXTree`) | regions and headings named; strip image named "4 of 6 kernels accepted. con-leche: declined. con-ron: declined"; h1 name "Demo. uses_ axiom" (UX-14) |
| `curl -sN /v/{run}/events` beside `select state … from runs` | `done` with `"result":"running"` 14 s before the run finished (UX-3) |
| `tools/follow.py` (390 px page following three submissions) | edge run announced finished while running; broken run announced correctly |
| `tools/slow.py` Slow 3G / 3G, 4x CPU, cold | FCP 4.5–4.8 s / 1.5–1.8 s; 132–158 kB, fonts 141 kB |
| `curl -H 'Accept-Encoding: br, gzip'` | HTML and CSS brotli; static files `max-age=31536000, immutable` |
| POST `/submit` with empty, `github.com/foo/bar` + `main`, `example.org`, 39-digit commit | 422 with field errors and next steps; form submission → status page without queue position (UX-6) |
| `POST /api/v1/statements/find` ×5 | "No match" for four verified statements in normal notation (UX-1) |
| `/api/v1/theorems?q=…` ×7 | docstring words not found (UX-4) |
| theorem page's check commands (clone, `lake build Demo.Basic`, `#check`, `#print axioms`, `lake env leanchecker Demo.Basic`, record hash) | all succeed; hash equals the page's |
| log page's check commands | entry hashes match; `openssl pkeyutl -verify` → "Signature Verification Failure" (UX-11) |
| `qed-verify witness keygen`, `witness run`, POST; `qed-worker register-witness`, POST | `unknown_witness`, then `agreement: agree` with 36 hashes compared (UX-8) |
| `lean --run pp.lean` (Lean 4.36.0) | `loadExts := false`: `Eq (instHAdd.hAdd n m) …`; `loadExts := true`: `n + m = m + n` (UX-1) |

Scripts: `/tmp/ux-pr30/tools/` (shoot.py, follow.py, keys.py, ax.py, slow.py, text.py).

not clean
