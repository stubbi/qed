# AGENTS.md

Guidance for people and coding agents working on QED. `CLAUDE.md` links here.

The visual design reference is [design.md](design.md). Read it before visual work.
Follow its approved decisions. Treat sections marked open as subjects for iteration.

## What QED is

QED (`https://qedsquare.com`) is the registry of record for Lean-verified results: mathematics, physics,
computer science, anything that builds in Lean 4. Every entry on the site was verified by QED itself.
A source's own claim that something compiles is never enough to list it.

## Ambition

QED is meant to become core infrastructure for science in the age of machine-made proofs: the
place where people and agents find out what has been proved in Lean, under which assumptions,
checked by what, and when. It must be the biggest collection of verified proofs on the planet and
the place everyone goes for them. Nothing less. Everything else in this file serves that.

Biggest means every theorem in every Lean project we can build: Mathlib, Physlib, CSLib, every
package in Reservoir, every public repository and submission, each declaration with its own page.
Design every table, query, queue, list and sitemap for millions of declarations and thousands of
projects, and show the size honestly: every count on the site comes from a query.

We judge our work by whether a first-time visitor comes back and tells others. A mathematician who
arrives on a theorem page from a search understands it in one read, trusts what it says because the
evidence is right there, and cites it. An agent that calls the MCP server once finds it the most
dependable tool it has: fast, precise, honest errors. Treat every page, error message and API
response as someone's first impression of QED. The UX for people and the experience for agents
have to be the best there is, at that size.

## Principles

When two of these pull in different directions, the earlier one wins.

1. **Only what we verified.** An entry is public only after a QED verification passed: an export
   of its declarations, made by a sandboxed build of the source or sent by the submitter and
   resolved against the pinned library image and the registry; a replay through every kernel QED
   runs; and an axiom check. A page says which of the two the export was, and says that QED
   compiled a source only when QED built that exact source. Anything else (queued, failed, imported
   claims) is labelled as such and is never indexed by search engines. Library constants rest on
   QED's own build of the pinned sources, which Lean's kernel checked at build time; QED's counted
   kernels do not check them again (ADR 0058).
2. **The Lean statement is the claim.** QED shows exactly what Lean checked. Whether a formal
   statement means what its authors say in prose is never part of a verdict. Author descriptions are
   labelled as the author's. Model reviews of that question are opinions: shown apart from the
   verdict, each naming the model and its version, the prompt version and the date, and never
   presented as a check (ADR 0001).
3. **No human in the loop.** Ingest, verification, listing and re-verification are automatic. A person
   may change code, configuration and policy, never a verdict.
4. **Evidence anyone can check.** Every verification produces a sealed attestation in an append-only,
   hash-chained log whose head is signed and published. Reproduction commands are on every page.
5. **People and agents are both users.** Everything the site does, the API and the MCP server do too,
   with errors that say what went wrong and what to do next.
6. **Fast is a feature.** Server-rendered HTML that works without JavaScript; one stylesheet; budgets
   are measured, not claimed.
7. **Natural, plain words.** No marketing voice, no hype, no filler. Say the thing, then stop.

## Layout

| Path | What |
| --- | --- |
| `crates/qed-core` | Domain types, database access (sqlx, Postgres), migrations, hashing, attestations, log signing |
| `crates/qed-web` | The site (server-rendered HTML), the REST API `/api/v1`, the MCP server `/mcp`, sitemaps, feeds, badges |
| `crates/qed-worker` | Declared projects (`QED_PROJECTS`), the job queue, verification orchestration, re-verification sweeps, log signing |
| `crates/qed-verify` | The verifier that runs inside a sandboxed job: build, export, multi-kernel replay, statement extraction |
| `crates/qed-learn` | Code without IO that the servers and the browser share: the export reader, the listing rule, the course's checked file and rules (`docs/learn.md`) |
| `crates/qed-learn-wasm` | `qed-learn` as a WebAssembly module with a C ABI, for the course check in the browser |
| `crates/qed-doi` | DOIs for verified records: suffixes, the `dois` table, the DataCite registrar (ADR 0002) |
| `crates/qed-review` | Model reviews of statements, stored as labelled opinions, within a monthly budget (ADR 0001) |
| `skill/` | The QED skill for agents (`skill/qed/SKILL.md`) |
| `migrations/` | SQL migrations, applied by `qed-core` at start |
| `web/` | Templates, the stylesheet, the few scripts, images |
| `deploy/` | Container images, `deploy/<image>/Dockerfile`; the Kubernetes manifests live in `stubbi/cloud` (`deploy/apps/qed`) |
| `scripts/` | Build, release and check scripts of the pipeline (`docs/deployment.md`); `scripts/tests` tests them |
| `.github/workflows/` | CI, Images (publishes `main`), Merge train, Production check, Search eval (measures search, gates nothing) |
| `docs/` | Architecture, decisions (`docs/decisions/NNNN-*.md`), operations |

## Commands

| Purpose | Command |
| --- | --- |
| Format, lint | `cargo fmt --all --check && cargo clippy --all-targets -- -D warnings` |
| Tests | `cargo test --all` (needs `DATABASE_URL` for database tests; `scripts/dev-db.sh` starts one) |
| Run the site | `scripts/dev.sh` |
| Licences and advisories | `cargo deny check` |
| Course judge for the browser | `rustup target add wasm32-unknown-unknown && scripts/check-learn-wasm.sh` (size budget and Node smoke test) |
| Pipeline tests | `TOOLS_DIR=.tools scripts/install-ci-tools.sh python && .tools/bin/python-ci -m unittest discover -s scripts/tests -t scripts/tests` |
| Check the tests catch each weakening | `.tools/bin/python-ci scripts/tests/mutate.py` |
| Build and check an image | `c=$(git rev-parse HEAD); t=main-$(date -u +%Y%m%d%H%M%S)-${c::7}; scripts/build-image.sh web $c $t load && scripts/smoke-image.sh web ghcr.io/stubbi/qed-web:$t $c $t` |
| Ship a branch | `scripts/ship.sh <branch>`: the pull request, the label `ship`, the merge; `docs/deployment.md` has the rest |

## Engineering standards

QED is built to the standard of infrastructure that others depend on. Best practice here means the
established, well-maintained choice with evidence behind it, not the newest one. A change that
departs from this section needs an ADR in `docs/decisions/`.

### Technology

| Concern | Choice |
| --- | --- |
| Services | Rust stable, tokio, axum, sqlx with compile-time checked queries, tracing |
| Data | PostgreSQL (CloudNativePG in production). One database until a measurement needs a second store |
| Pages | HTML rendered on the server from compile-time checked templates; no client framework; one stylesheet; a few small scripts |
| Checking | `qed-verify` is the only path to a verdict: one pod per step under gVisor, the kernels of each toolchain's measured profile, `lake comparator` for pairs (ADR 0003). PISA is not used |
| Evidence | SHA-256, canonical JSON (RFC 8785), Ed25519 signatures, the public Sigstore Rekor log |
| Infrastructure | Kubernetes from GitOps in `stubbi/cloud` (Flux, OpenTofu); nothing is changed by hand |

### Architecture

- Ports and adapters. Domain logic depends on traits (store, executor, log storage, PISA client,
  source adapters, clock). Concrete adapters are chosen in one place at start-up. Tests use
  in-memory adapters and fakes.
- One trust boundary, written down in `docs/verification.md`. The trusted side reads only exports,
  kernel exit codes and hashes. A change that touches the boundary gets a second reviewer.
- Jobs are idempotent and resumable. Every external call has a timeout and a retry policy. Nothing
  waits forever, and every failure ends in a recorded state.
- Schema changes are additive migrations. The API is versioned (`/api/v1`); its OpenAPI document is
  generated from the code and a test fails when they disagree.
- Observability from the first commit: structured logs, Prometheus metrics, OpenTelemetry traces,
  and an alert for every failure a user could notice before we do.

### Code quality

- Every commit passes `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test`, and `cargo deny check` (licences and security advisories).
- No `unwrap` or `expect` outside tests and start-up. No `unsafe` without a comment that shows why it
  is sound. Errors carry context and reach the user as a code, a message and a next step.
- Tests at every level: unit and property tests for parsing, hashing and canonical JSON; integration
  tests against a real Postgres; end-to-end tests of the site in a browser; the verifier's attack
  corpus, which only grows.
- Small modules with one job, names from the domain, comments that explain why. Dead code is deleted.
- Few dependencies, each maintained and pinned in `Cargo.lock`. Images are built from pinned base
  digests, run as non-root on a minimal base, and ship with an SBOM and a cosign signature.
- Performance budgets are tests: page weight, server time, and query plans of the busiest pages.

### Review

Every change is reviewed by someone who did not write it, a person or a fresh agent, against this
file. A change gets at most three review rounds. It merges after the first round that leaves no
Medium or higher finding open. Findings from the third round are fixed without a fourth round.

## Keep improving

There is always something that can be improved. Finding it is part of every task.

- **Improvement passes never stop.** One fresh reviewer at a time takes the next focus in this
  rotation, on what is in `main` and live: the experience for people on every device; the experience
  for agents doing real tasks over MCP and the API; code quality and architecture; performance at
  millions of declarations; security and the trust boundary; search engines, words and voice;
  accessibility in depth; and other platforms (registries, Lean search tools, Mathlib's docs,
  Reservoir, arXiv, Wikipedia, GitHub, Hugging Face, crates.io) for what they do better.
- **Findings become issues** in stubbi/qed, labelled `improvement` with a severity and the evidence
  (page, command, screenshot, file and line). Medium and higher are fixed in small pull requests that
  go through the review rounds; Low ones wait in the backlog and are picked up with nearby work.
- **Nothing we built gets worse.** A quality worth keeping (a page budget, a query plan, an
  accessible name, a guarantee of the log) gets a test that fails when it is lost, in the same
  pull request that adds it.
- **Measure before and after.** A change made to improve something states the number or the
  screenshot from before and after.

## Rules

- `main` is production. Changes land through pull requests with green checks. Images are built from
  `main`; `stubbi/cloud` deploys them.
- A verdict is data written only by the worker from a verification run. No code path, admin tool or
  migration edits a verdict or an attestation after the fact.
- Every page and API response that shows an entry shows its verification status and the date of the
  run behind it.
- Statement fidelity is never a verdict. Words such as "solves", "proves the conjecture", "true" are
  only used about the exact Lean statement. A model review may say a statement looks faithful or
  not; the page says which model said so, and the verified status does not change.
- Accessibility: WCAG 2.2 AA. Check every UI change at 390 and 1280 px, light and dark, with the
  keyboard only.
- SEO: every public page has a canonical URL, a title that names the thing, a meta description, and
  structured data; nothing unverified is indexable. "Search and agents" below has the rules for
  each part.
- Other registries, catalogues and the projects that motivated QED are internal context. They may
  appear in internal research docs (`docs/sources.md`, `docs/distribution.md`, `docs/product.md`,
  `docs/research/`),
  never on the site, in the API or MCP, in metadata, the README or marketing. No comparisons, no
  "based on" or "inspired by". Provenance is a fact and stays: every entry links its repository,
  commit and licence, the same way for every source. Before the repository goes public, the
  internal docs move out of it.
- Commit subjects: imperative, under 72 characters, scoped (`feat(web): …`, `fix(verify): …`).

## Search and agents

People find QED through search engines, and more and more through the agent they prove with. Both
read the same pages. Apply these rules whenever a page is added, changed, moved or removed, in the
same pull request.

### The head

- Every page builds its `<head>` with `Meta::new` in `crates/qed-web/src/pages/mod.rs`. A page
  whose thing lives somewhere (a theorem in a project, an episode in a course) names that place
  with `Meta::in_context`. No template writes its own title, description, canonical, robots or
  JSON-LD.
- Title: `{thing} · {context} · QED`, made by `page_title`. The delimiter is a middle dot with a
  space on each side, never `|`, `-` or a dash. The thing comes first, in the words people search
  for: the Lean name of a declaration, the name of a project, the handle of a profile. The context
  says where the thing lives, such as the project. The site name comes last, once. Aim for 30 to 60
  characters. A docs page names what it is for, such as "Connect your agent over MCP and the
  API". A short Lean name may give a shorter title, which is fine. A long Lean name is never
  shortened: `page_title` first shortens a context that is a path to its last part
  (`leanprover-community/batteries` to `batteries`), then leaves the context out.
- Description: one or two plain sentences, 120 to 160 characters, different on every page. It says
  what the page holds. An entry's description starts with its name, project, status and the date
  of the run behind it; the Lean statement fills the rest and may end in an ellipsis. It follows
  the Writing rules below. `Meta` cuts anything longer than 160 characters at a word.
- Canonical: the absolute URL of the page's own address on the canonical origin, built by
  `st.cfg.url`. Query strings for filters, sort order or pages are not part of it.
- Open Graph tags come from `Meta`. X reads them too, so a page sends only `twitter:card` besides.
  `og_title` is the page's own name, without the context and ` · QED`. A page with its own preview
  image (a theorem, an episode) sets it, with an alt text that says what the image shows.
- The site's `Organization` names QED with "Lean" in its alternate names and description. "QED"
  alone means many things; "QED", "Lean" and "verified proofs" together mean this registry.

### What search engines may index

- Indexable: verified entries and the pages built from them, the docs, the course and the press
  page. A page shows its verification status and date wherever it shows an entry.
- `Meta::noindex` (`noindex, follow`) on everything else: anything not verified, queued, failed or
  being checked again, search and filtered results, pages after the first, signed-in views, account
  pages, empty profiles. Pages send the `X-Robots-Tag` header as well, and responses that are not
  HTML send only the header.
- `robots.txt` disallows only `/internal/`, and the crawlers that only train models when
  `QED_AI_TRAINING=disallow`. Everything else stays open: a crawler has to fetch a page to read its
  `noindex`, and a `Disallow` would let it keep the URL indexed.

### Sitemaps and addresses

- Every indexable page is in exactly one sitemap, and no other page is. Docs pages are listed in
  `sitemap_pages` in `crates/qed-web/src/seo.rs`. Entries go in the sharded sitemaps.
- `lastmod` is the date the content last changed, for an entry the date of its latest
  verification. It is never the time of the request.
- An address, once public, keeps working. A page that moves answers 308 to its new address, and
  the sitemap, `llms.txt`, feeds, the data files and IndexNow move with it. A page that is removed
  leaves the sitemap in the same change.
- IndexNow learns of every public theorem page whose status, statement or visibility changes: triggers queue
  it and qed-web sends the queue once a minute (`seo::send_changed_pages`, migration 0444), when
  `QED_INDEXNOW_ENABLED` is set. A private page's address is never sent. A new kind of indexable
  page joins that queue in the same pull request. `POST /internal/indexnow` sends pages by hand.
- Native releases and their proof pages (`/r/…`) are not in the sitemaps and have no Markdown copy
  yet (#303).
- `/.well-known/security.txt` (`seo::security_txt`, RFC 9116) names the reporting channel of
  `SECURITY.md`. When that channel changes, both change in the same pull request.

### Structured data

- Add it with `Meta::ld`. It adds the site's `Organization` node to every page.
- Choose the schema.org type for what the page is, and fill it only with what the page shows:
  `WebSite` with a `SearchAction` on the home page, `SoftwareSourceCode` for theorems, projects and
  releases, `ProfilePage` for profiles, `Course`, `VideoObject` and `LearningResource` for the
  course, `Dataset` for the data files, `TechArticle` for docs.
- Every node carries the properties its type needs: an `Article` or `TechArticle` has
  `headline`, `datePublished`, `dateModified` and `author` (the site's `Organization`).
- Dates in structured data are the dates of verification runs, or for docs the date of the last
  change. Never use a type that states a judgement of truth or quality, such as `ClaimReview`,
  `Review` or a rating.

### For agents

- Every entry page and profile has a Markdown copy at the same address with `.md`, or with
  `Accept: text/markdown`, and so do the home page and `/connect`. `meta.markdown` links it. A new
  kind of entry page gets one in the same change.
- `llms.txt` (`seo::llms`) lists every section of the site an agent may need. A new section goes
  there in the same change.
- A new capability reaches the API, the MCP server, `connect.md` and `skill/qed/SKILL.md` in the
  same change. An MCP tool's description says what it returns and when to use it, in the words an
  agent working on a Lean proof would use.

### Checking

- Each page type is read by `check_head` in `crates/qed-web/tests/common/mod.rs`, which enforces
  the title, description, canonical, robots and structured data rules above. A new page type gets
  a `check_head` call in the same change.
- Before a change to pages, and again once it is live, run
  `squirrel audit https://qedsquare.com --level full --no-publish`. Give the scores and the new
  findings in the pull request, the second run in a comment.

## Writing

Everything we publish, in the interface, the docs, commits and posts, reads as written by a careful
human editor. Short declarative sentences, specific nouns and numbers, one idea per sentence.

Never use: em-dash asides; "not X, but Y" or "isn't just X"; lists of three for rhythm; a headline
with a colon and a reveal; rhetorical questions; exclamation marks; emoji; title-case marketing
headlines; "seamless", "robust", "leverage", "delve", "unlock", "empower", "elevate", "landscape",
"journey", "at its core", "it's worth noting", "whether you're … or …", "game-changer",
"cutting-edge", "comprehensive", "powerful". Grep for them before a change is done.

## Design consistency

Every page looks and behaves as one site. [design.md](design.md#design-system) records the design
system: colour tokens, radii, control sizes, page heads, sections, lists, tabs, notices and
squares. The landing, the profile, the signed-in home and the record pages set the pattern for
anything it does not settle.

- Build from what exists. A new page uses the document shell and one of the page heads in
  design.md. A new control, list or box reuses an existing class or pattern before it gets its own.
- Colours come from the tokens. Rules use `var(--…)`, never a raw value that a token holds. A new
  colour becomes a token, with its contrast checked, in the change that adds it.
- Radii are 0 for the square, 2 px for controls, 3 px for containers and 50 % for avatars and the
  activity grid. Nothing else, and no fully rounded pills.
- Controls are 32, 36, 44 or 48 px tall, as design.md assigns them; the header search is 30 px. One primary action per view,
  light; every other button outlined.
- A change that adds or alters a visual pattern updates design.md in the same pull request. A
  mockup is not a decision until design.md records it. When a mockup and design.md disagree,
  design.md wins until the user decides otherwise.
- Sessions or agents that work on pages at the same time say which templates and selectors they
  own, and do not edit each other's until those merge.
- `crates/qed-web/tests/design.rs` fails on a radius outside the set and on a token's value written
  into a rule instead of its variable. Fix the rule, never the test. A new token joins its list.
- Review every visual change against design.md at 390 and 1280 px, with the keyboard, beside one
  reference page. Report differences from the reference as findings.

## Brand

The mark is the word QED followed by a solid square, the end-of-proof sign (∎). The square is the one
shape the identity is built from: the logo, the favicon, the strip of kernel verdicts on run pages and in a theorem's run detail, with one
square per kernel of the run (filled when a kernel accepted, outlined when it did not run, struck
through when it rejected, half filled when it declined an axiom, barred when it gave no verdict),
the single status square in lists, cards and suggestions,
the end mark of a lead paragraph, the verified badge, preview images, and loading and empty states. Use
it with intent and nowhere else. An advisory kernel's square is drawn short and at full colour,
never faint, so that it keeps the contrast of the others. This holds wherever the strip appears.

In text the name is QED. That covers sentences, page titles, metadata, the README, posts, and the
names of the X account, the LinkedIn Page and every other profile. Never type a square after the
name (∎, □, ■) and never stand a full stop in for it. Fonts draw ∎ at different sizes, and many draw
it as a tall rectangle, so a typed square cannot keep the mark's proportions. Screen readers read it
aloud, and it gets in the way of search and mentions. The square appears where it is drawn: the logo
files, the favicon, and avatars made from the compact mark. Handles and URLs are `qedsquare`.
