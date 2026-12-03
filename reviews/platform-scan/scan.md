# Improvement pass: other platforms (internal)

Status: scan of 2 Dec 2026 against `web` at 6e94a80 and `main` docs. Internal: this note names other
platforms. Issues #5 to #27 in stubbi/qed, labelled `improvement`, were filed from it on 2 Dec 2026
and name none of them (AGENTS.md, Rules). Each issue body ends with "Evidence: internal note
platform-scan, item N", where N is the item number below.

Method: read AGENTS.md, docs/product.md, docs/research/registries.md, docs/sources.md,
docs/distribution.md, the site docs (web.md, api.md, mcp.md, seo.md, web-status.md) and the review
report web-pass1/report.md. Then read the public pages and papers below with web search and fetch.
No scripts were run against these sites; nothing was signed up for or posted. Each candidate was
checked against product.md, the ADRs, sources.md and the review report, and against the code
(`grep` in `crates/` and `migrations/`). Items already planned or already found are listed at the end.

Ranking: benefit to first-time visitors and agents at millions of entries, then severity, then
effort. Severity is the size of the product gap (High, Medium, Low). Effort is S (days), M (one or
two weeks), L (more, or needs an ADR and a new component).

## Ranked improvements

| # | Improvement | Severity | Effort | Issue |
| --- | --- | --- | --- | --- |
| 1 | Index a model-written reading of each statement for search | High | L | #5 |
| 2 | Keep theorem links working through renames and deprecations | High | M | #6 |
| 3 | Batch reads and field selection in the API and MCP | High | M | #7 |
| 4 | Search by the constants a statement mentions and by its shape | High | L | #8 |
| 5 | Common names of famous theorems on pages and in search | High | M | #9 |
| 6 | Dated, partitioned data snapshots with a manifest | High | M | #10 |
| 7 | Public archive of each verified commit, with SWHIDs | High | M | #11 |
| 8 | How to use a theorem in a Lean project | Medium | S | #12 |
| 9 | Citations in formats reference managers read | Medium | S | #13 |
| 10 | Find verified theorems from a proof goal | Medium | L | #14 |
| 11 | Rank search results by how widely a theorem is used | Medium | M | #15 |
| 12 | Math and declaration names in docstrings | Medium | M | #16 |
| 13 | Resolve a Lean name without its project | Medium | S | #17 |
| 14 | Conditional requests (ETag, 304) | Medium | S | #18 |
| 15 | MCP protocol 2026-07-28 and task handles for runs | Medium | M | #19 |
| 16 | Match counts by project, field, status and axiom | Medium | M | #20 |
| 17 | Authors from the source's citation files | Medium | S | #21 |
| 18 | Claimed authors in DOI metadata with their researcher ids | Medium | M | #22 |
| 19 | `llms-full.txt` | Low | S | #23 |
| 20 | A new version for each MCP registry publish | Low | S | #24 |
| 21 | MCP completions for resource template arguments | Low | S | #25 |
| 22 | One concept DOI per project | Low | S | #26 |
| 23 | Keyboard shortcuts | Low | S | #27 |

## 1. Index a model-written reading of each statement for search

- Platforms: LeanSearch, LeanExplore, Lean Finder.
- URLs: https://arxiv.org/html/2403.13310v2 , https://arxiv.org/html/2506.11085v1 ,
  https://arxiv.org/html/2510.15940v2
- What they do: LeanSearch has an LLM turn every Mathlib declaration into an informal name and
  statement, using the formal statement, its docstring and the definitions the statement links to,
  and indexes formal and informal text together. Adding the informal text alone raised nDCG@20 from
  0.593 to 0.701 and R@10 from 0.687 to 0.845 (Table 5); with query rewriting nDCG@20 reached 0.733.
  LeanExplore writes informal descriptions in dependency order, so each description sees those of
  its dependencies, and scores name, docstring, informal description, statement and path with BM25+
  next to embeddings. Lean Finder takes informalized statements as one of four query types and beat
  LeanSearch on Recall@1 (64.2% against 49.2% on informalized statements).
- QED today: words and names over `theorems.search` (GIN), plus PISA's search by meaning. A
  declaration without a docstring has only its Lean name and statement to match a query in words.
- What QED should do: a worker job writes one plain-English reading per listed statement, in
  dependency order, recording model, version, provider, prompt version, date and input hash (the
  ADR 0001 pattern). Index it for word and embedding search. Show it on pages only as a labelled
  model reading, apart from the verdict and the author's docstring, or not at all in the first step.
  Results say which field matched. Needs an ADR next to ADR 0001.
- Who benefits: first-time visitors who search in words; agents that search in natural language.
- Severity High. Effort L.
- Not covered by: product.md (search by statement and by text), review UX-1 (names), AX-1 (statement
  lookup).

## 2. Keep theorem links working through renames and deprecations

- Platforms: Wikipedia/MediaWiki, Mathlib's deprecation practice, pkg.go.dev, OpenAlex.
- URLs: https://meta.wikimedia.org/wiki/Don%27t_delete_redirects ,
  https://leanprover-community.github.io/archive/stream/287929-mathlib4/topic/Deprecation.20.26.20recycling.20lemma.20names.html ,
  https://go.dev/wiki/Deprecated , https://help.openalex.org/access/snapshot/
- What they do: a moved Wikipedia page leaves a redirect, and the community keeps redirects because
  external links and bookmarks point at them ("Cool URIs don't change"). Mathlib renames lemmas with
  deprecated aliases and aims to keep them about six months; names are sometimes recycled for a
  different statement. pkg.go.dev hides deprecated identifiers. OpenAlex ships `merged_ids.csv.gz`
  mapping each merged-away id to the surviving one, and `deleted_ids.csv.gz`.
- QED today: `/t/{project}/{name}` is keyed by name (`crates/qed-web/src/lib.rs:82`). No code reads
  the `deprecated` attribute (`grep -rn deprecated crates/ migrations/` is empty). A deprecated alias
  is listed as a theorem of its own; when the alias is deleted the old URL 404s; when the name is
  reused, the old URL shows a different statement without notice. ADR 0002 makes a changed statement
  a new entry with a new DOI.
- What QED should do: read `deprecated` (replacement, since) from the export; show it on the page,
  in the API and MCP; rank aliases below their targets; 301 a vanished name to the same type hash's
  new name at the next verified commit; when a name now means a different statement, keep the old
  record at a version address with a notice; publish renames in the data export.
- Who benefits: readers from old links in papers and forums; agents that would otherwise use a
  deprecated name or cite a dead link.
- Severity High. Effort M.
- Not covered by: review UX-18 (404 suggests nothing; about typos, not history).

## 3. Batch reads and field selection in the API and MCP

- Platforms: Semantic Scholar Graph API; Anthropic's tool-writing guidance.
- URLs: https://webflow.semanticscholar.org/product/api/tutorial ,
  https://anthropic.com/engineering/writing-tools-for-agents
- What they do: the `fields` parameter "allows users to specify what data they want returned";
  batch endpoints take many ids in one request; the tutorial says to use batch or bulk versions for
  large quantities. The tool guidance recommends a `response_format` of concise or detailed (a
  concise Slack response used about a third of the tokens: 72 against 206), sensible defaults for
  pagination and truncation, and notes Claude Code caps a tool response at 25,000 tokens by default.
- QED today: review measured `find_statement` at 15.7 kB with limit 3, `get_theorem` 9.4 kB,
  `get_verification` 30.7 kB. `docs/web-status.md:80` lists "a batch call for many names at once,
  and a field selector" as missing. No issue tracks it.
- What QED should do: `fields=` on REST reads and lists; `detail: concise | full` on MCP tools,
  concise by default for lists; `POST /api/v1/theorems/batch` and an MCP `get_theorems` for up to 100
  `{project, name}` refs, one answer per ref; a list form of `statements/find`. Status and the date
  of the run stay in every shape (AGENTS.md rule).
- Who benefits: agents; mirrors.
- Severity High. Effort M.
- Not covered by: AX-7 (one item shape, outputSchema), AX-9 (limit caps).

## 4. Search by the constants a statement mentions and by its shape

- Platforms: Loogle; GitHub code search.
- URLs: https://loogle.lean-lang.org/ ,
  https://docs.github.com/en/search-github/github-code-search/understanding-github-code-search-syntax
- What they do: Loogle finds lemmas whose statement mentions a constant (`Real.sin`), whose name
  contains a string (`"differ"`), that contain a subterm (`_ * (_ ^ _)`, non-linear `?a`), or whose
  conclusion matches (`|- _ < _ → tsum _ < tsum _`), and combines filters with commas. GitHub code
  search takes qualifiers (`repo:`, `language:`, `path:`, `symbol:`) and boolean operators in one box.
- QED today: `declarations.uses` mixes constants of the type and of the proof
  (`migrations/0001_registry.sql:94`), with a GIN index; search reads words and names; filters are
  URL parameters only.
- What QED should do: store statement constants apart from proof constants, index them, accept
  `mentions:` and other qualifiers in the search box and as API and MCP parameters; later match
  conclusion and subterm patterns on the exported type (an ADR picks the matcher).
- Who benefits: Lean users and agents who know the objects involved and not the name.
- Severity High. Effort L (constants alone M).

## 5. Common names of famous theorems on pages and in search

- Platforms: Lean community "1000+ theorems" page (backed by Mathlib `docs/1000.yaml`), Wikidata,
  Wikipedia.
- URL: https://leanprover-community.github.io/1000.html
- What they do: each named theorem links its Wikidata Q-id (Binomial theorem, Q26708) to the Mathlib
  declaration (`add_pow`) with docs and source links and an author; 244 are formalized. Wikidata
  carries labels in many languages.
- QED today: titles are Lean names (`Nat.exists_infinite_primes · Mathlib · QED`). sources.md:133
  lists `100.yaml` and `1000.yaml` for "famous-theorem pages and sameAs links"; nothing is built and
  product.md does not plan it.
- What QED should do: import the names with their source; show "Known as" under the h1, labelled
  with where the name comes from and with the note that QED checked the Lean statement only; put the
  name in the title, description, search index and JSON-LD (`alternateName`, `sameAs`); a list page
  of named theorems; other languages for search only.
- Who benefits: first-time visitors from search engines who search a theorem by its common name;
  agents asked whether a named result is formalized.
- Severity High. Effort M.

## 6. Dated, partitioned data snapshots with a manifest

- Platforms: OpenAlex, crates.io, Semantic Scholar datasets, Hugging Face.
- URLs: https://help.openalex.org/access/snapshot/ ,
  https://rust-lang.github.io/rfcs/3463-crates-io-policy-update.html ,
  https://webflow.semanticscholar.org/product/api/tutorial ,
  https://huggingface.co/docs/dataset-viewer/croissant
- What they do: OpenAlex publishes JSONL and Parquet partitioned by `updated_date=YYYY-MM-DD/`, part
  files of up to 400,000 records, and a `manifest.json` with `record_count` and `content_length`
  written after all files, so its presence means the copy is complete; merged and deleted ids are
  separate files. crates.io publishes a database dump every 24 hours at a fixed URL and limits API
  users to one request a second. Semantic Scholar serves diffs between releases as update and
  delete files. Hugging Face generates Croissant JSON-LD for each dataset with typed fields and a
  Parquet distribution.
- QED today: `/data/theorems.jsonl` is streamed from Postgres on every request
  (`crates/qed-web/src/seo.rs:440`, `max-age=3600`): one file, no manifest, counts, checksums,
  increments or withdrawals.
- What QED should do: immutable dated snapshots in object storage, JSONL and Parquet, with a
  manifest (counts, sizes, SHA-256, schema version, the log head they cover) written last; daily
  change partitions with withdrawals and renames; Croissant metadata on `/data`. Keep the live
  stream for small use; the Lab plan's streaming API and licence stay separate.
- Who benefits: AI labs, dataset builders, mirrors and agents that would otherwise crawl pages.
- Severity High. Effort M.

## 7. Public archive of each verified commit, with SWHIDs

- Platforms: Software Heritage; npm.
- URLs: https://sofairoa.github.io/documentation/16-step-6 ,
  https://swhid.org/specification/v1.2/6.Qualified_identifiers/ ,
  https://docs.npmjs.com/viewing-package-provenance/
- What they do: Software Heritage's "Save code now" takes `POST
  /api/1/origin/save/git/url/{origin}/`. A qualified SWHID names exact bytes and lines:
  `swh:1:cnt:…;origin=…;visit=swh:1:snp:…;anchor=swh:1:rev:…;path=/…;lines=9-15`. npm checks the
  linked source commit and repository and warns on the package page when either is gone.
- QED today: pages link the repository and commit on the forge. registries.md promises "our own
  archive of every source"; ADR 0002 promises that a record with a DOI keeps a page when its source
  disappears. A deleted repository breaks the public reproduction commands.
- What QED should do: after a run passes, request a public archive of the origin; store the
  snapshot and revision SWHIDs; show a SWHID with `lines=` for the proof on the theorem page;
  re-check origins and show where the archived copy is when the forge copy is gone. SWHIDs go into
  records written after the change; old attestations stay as they are.
- Who benefits: readers and reviewers years later; anyone who reproduces a run.
- Severity High. Effort M.

## 8. How to use a theorem in a Lean project

- Platforms: crates.io and lib.rs, Hugging Face, pkg.go.dev.
- URLs: https://lib.rs/install/libmacchina , https://huggingface.co/docs/hub/datasets-usage
- What they do: lib.rs shows `cargo add libmacchina` and the `Cargo.toml` line; Hugging Face's "Use
  this dataset" button copies the code to load a dataset per library.
- QED today: "Check it yourself" (`crates/qed-web/src/pages/theorem.rs:669-676`) builds the project
  and prints the statement. Nothing shows how to depend on it.
- What QED should do: a "Use it" block with the `require` entry for `lakefile.toml` and
  `lakefile.lean` pinned to the verified commit, the `import` line and a `#check`; the same fields in
  `get_theorem`; a note when the toolchain differs; pairs say they are not libraries.
- Who benefits: first-time Lean users; agents writing proofs that need the lemma.
- Severity Medium. Effort S.

## 9. Citations in formats reference managers read

- Platforms: DataCite content negotiation, Zenodo (InvenioRDM), FAIR Signposting, Zotero, GitHub.
- URLs: https://support.datacite.org/docs/datacite-content-resolver ,
  https://inveniordm.docs.cern.ch/reference/export_formats ,
  https://www.casrai.org/guides/fair-signposting-profile-http-link-headers-pid-discovery ,
  https://www.zotero.org/support/dev/exposing_metadata ,
  https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/customizing-your-repository/about-citation-files
- What they do: one DOI returns CSL JSON, BibTeX, RIS, a formatted citation (`text/x-bibliography;
  style=apa`), schema.org JSON-LD or Codemeta by `Accept` header. Zenodo exports BibTeX, CSL,
  DataCite XML and JSON, Dublin Core, DCAT-AP and MARCXML, and emits Signposting links (`cite-as`,
  `describedby`, `item`, `license`, `author`, `type`). Zotero reads Highwire `citation_*` tags,
  Dublin Core, COinS and unAPI. GitHub's "Cite this repository" gives APA and BibTeX.
- QED today: BibTeX `@misc` and plain text (`theorem.rs:362`); no RIS or CSL JSON, no content
  negotiation on the page address, no metadata a reference manager reads. distribution.md says
  theorem pages must not carry `citation_*` tags (Scholar), while ADR 0002 says they carry
  `citation_doi`; Dublin Core avoids that conflict.
- What QED should do: `cite.bib`, `cite.ris`, `cite.csl.json` and the same by `Accept`; Dublin Core
  meta tags; Signposting `Link` headers; status and run date in every format (UX-5 covers
  conditional).
- Who benefits: researchers who cite; agents producing bibliographies.
- Severity Medium. Effort S.

## 10. Find verified theorems from a proof goal

- Platforms: Lean State Search, Lean Finder.
- URLs: https://leanprover-community.github.io/archive/stream/219941-Machine-Learning-for-Theorem-Proving/topic/Lean.20State.20Search.3A.20Search.20Mathlib.20theorems.20with.20proof.20states.html ,
  https://arxiv.org/html/2510.15940v2
- What they do: Lean State Search takes the current main goal from a tactic and returns ranked
  premises. Lean Finder accepts raw and augmented proof states; on augmented states its Recall@1 is
  24.6% against 4.99% for Lean State Search.
- QED today: `find_statement` takes a statement or a hash; search takes words.
- What QED should do: a `goal` input (hypotheses and `⊢` target as Lean prints them) on search and
  MCP, matched by conclusion and constants (item 4) and by meaning (item 1); each answer with
  status, statement and the use block (item 8); clear errors when the goal does not parse.
- Who benefits: agents in the middle of a proof; Lean users.
- Severity Medium. Effort L.

## 11. Rank search results by how widely a theorem is used

- Platforms: LeanExplore, pkg.go.dev.
- URLs: https://arxiv.org/html/2506.11085v1 ,
  https://go.googlesource.com/pkgsite/+/880f8cc95c4a3e982022581a65fa05764ca1a631
- What they do: LeanExplore adds log-transformed PageRank over the dependency graph (weight 0.2)
  to semantic (1.0) and BM25+ (1.0) scores. pkgsite stores `ln_imported_by_count` because both its
  package and symbol search use it in scores.
- QED today: search ranks up to 2,000 matches by text score with an exact-name bonus
  (`crates/qed-core/src/read/search.rs:182-241`); "Used by" counts exist on pages only.
- What QED should do: a dependents count per theorem in a summary view; add `ln(1 + used_by)` with a
  small weight; show "Used by N" in results; measure on a fixed query set before and after.
- Who benefits: everyone who searches a common word at millions of entries.
- Severity Medium. Effort M.

## 12. Math and declaration names in docstrings

- Platforms: Mathlib docs (doc-gen4); MDN/web-features for MathML.
- URLs: https://leanprover-community.github.io/archive/stream/287929-mathlib4/topic/LaTeX.20in.20docstrings.html ,
  https://leanprover-community.github.io/archive/stream/270676-lean4/topic/doc-gen4.20linking.20specification.html ,
  https://web-platform-dx.github.io/web-features-explorer/features/mathml
- What they do: Mathlib's docs render LaTeX in docstrings; doc-gen4 links every name in backticks
  that it finds in the global or local namespace. MathML is Widely Available (Chrome 109, Firefox,
  Safari) since 12 Jul 2025.
- QED today: `render::docstring` (`crates/qed-web/src/render.rs:93`) handles paragraphs, code, bold,
  italics and links; `$…$` is shown raw and backticked names are plain code. Review UX-25 covers raw
  LaTeX in titles only (Low).
- What QED should do: TeX to MathML on the server (no script, CSP unchanged), TeX kept as an
  annotation; link backticked names that have QED pages; TeX shown as code when conversion fails.
- Who benefits: mathematicians reading a theorem page; screen reader users.
- Severity Medium. Effort M.

## 13. Resolve a Lean name without its project

- Platforms: docs.rs, pkg.go.dev.
- URLs: https://docs.rs/about/redirections , https://pkg.go.dev/about
- What they do: `docs.rs/clap` goes to the latest version; `docs.rs/clap::Command` goes to the
  latest docs and searches for the item. pkg.go.dev has `y` for the canonical URL.
- QED today: every theorem address needs the project; `get_theorem` requires `project`. UX-1 covers
  exact names inside search; AX-5 covers case.
- What QED should do: `/n/{Lean.Name}` redirects when one listed theorem has the name and lists the
  projects otherwise (noindex); `get_theorem` without `project` does the same.
- Who benefits: people pasting a name from a paper or an error; agents that know only the name.
- Severity Medium. Effort S.

## 14. Conditional requests (ETag, 304)

- Platform: GitHub REST API.
- URL: https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api
- What it does: most endpoints return `etag`, many `last-modified`; an authorized conditional
  request answered 304 does not count against the primary rate limit.
- QED today: no `ETag` or `Last-Modified` anywhere (`grep -rni etag crates/qed-web/src` is empty);
  every request counts against 600 reads a minute.
- What QED should do: ETags and `Last-Modified` on theorem, run, log entry, project, feed, sitemap
  and data responses (JSON, HTML and markdown); 304 that does not count against the read limit.
- Who benefits: agents and mirrors that poll; feed readers; crawlers; the database.
- Severity Medium. Effort S.

## 15. MCP protocol 2026-07-28 and task handles for runs

- Platform: MCP specification.
- URL: https://modelcontextprotocol.io/specification/2026-07-28/changelog
- What it does: removes the initialize handshake and sessions, adds `server/discover` (MUST),
  `resultType` on results, `ttlMs` and `cacheScope` on list and read results, deterministic
  `tools/list` order (SHOULD), and moves tasks to an extension with `tasks/get` polling and task
  handles that servers may return without opt-in.
- QED today: stateless already; answers 2025-11-25 to a client that asks for 2026-07-28 (mcp.md).
- What QED should do: serve both versions; cache hints; deterministic tool order; submit tools
  return a task handle (alongside AX-2's `get_submission`).
- Who benefits: agents and MCP clients on the current protocol.
- Severity Medium. Effort M.

## 16. Match counts by project, field, status and axiom

- Platform: OpenAlex.
- URL: https://developers.openalex.org/guides/grouping.md
- What it does: `group_by` returns `key`, `key_display_name` and `count` per group.
- QED today: search says how many matched (capped) and ranks 2,000; no breakdown.
- What QED should do: counts beside results (labelled when computed over the capped set), each a
  link that adds the filter; `group_by=` in the API and MCP.
- Who benefits: visitors facing thousands of matches; agents asking how many theorems of a project
  use a given axiom.
- Severity Medium. Effort M.

## 17. Authors from the source's citation files

- Platforms: GitHub (CITATION.cff); formalization.yaml (sources.md:141).
- URL: https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/customizing-your-repository/about-citation-files
- What it does: a `CITATION.cff` on the default branch adds "Cite this repository" with APA and
  BibTeX; `preferred-citation` points to a paper.
- QED today: BibTeX author is `{<project> contributors}` (`theorem.rs:363`).
- What QED should do: read `CITATION.cff`, `codemeta.json` and `formalization.yaml` at the verified
  commit; show authors labelled as the source's; use them in every citation format; show the
  preferred citation; never invent authors.
- Who benefits: authors; people who cite.
- Severity Medium. Effort S.

## 18. Claimed authors in DOI metadata with their researcher ids

- Platforms: DataCite and ORCID auto-update.
- URL: https://datacite.org/blog/explaining-the-datacite-orcid-auto-update/
- What it does: DataCite pushes a new DOI to a researcher's ORCID record "whenever an ORCID is found
  in our metadata", with the researcher's permission; the researcher is notified and can accept.
- QED today: ADR 0002 names QED as creator and links authors only as related identifiers, so no
  person identifier is in the metadata. product.md plans sign-in with ORCID.
- What QED should do: when an author signs in and claims work, add them as a contributor with their
  identifier on those DOIs and update the DOI; show the identifier on the page; amend ADR 0002.
- Who benefits: authors; the "credit that follows the work" promise in product.md.
- Severity Medium. Effort M.

## 19. `llms-full.txt`

- Platform: Mintlify (measurement).
- URL: https://mintlify.com/blog/how-often-do-llms-visit-llms-txt
- What it shows: over 7 days and 25 companies, `llms-full.txt` had a median of 79 visits against 14
  for `llms.txt`. The sample is small and the authors sell the tool, so it is directional.
- QED today: `/llms.txt` links markdown copies (seo.md); no single-file form.
- What QED should do: `/llms-full.txt` built from the same markdown pages, listed in `llms.txt`,
  with a size budget test. AX-3 covers what the docs say.
- Severity Low. Effort S.

## 20. A new version for each MCP registry publish

- Platform: MCP Registry.
- URL: https://modelcontextprotocol.io/registry/versioning
- What it says: the version "MUST be unique for each publication"; once published it cannot change;
  semver recommended; prerelease versions for registry-only updates. `server.json` also takes
  `repository`.
- QED today: `server_json` uses `CARGO_PKG_VERSION`, 0.1.0 (`crates/qed-web/src/mcp.rs:497`); mcp.md
  says CI publishes it. A second publish without a crate version bump is refused, and the registry
  keeps the old description.
- What QED should do: a version per release, publish only when the record changes, `repository` once
  the repository is public, a test that ties the version to the tool list.
- Severity Low. Effort S.

## 21. MCP completions for resource template arguments

- Platform: MCP specification.
- URL: https://modelcontextprotocol.io/specification/2025-11-25/server/utilities/completion
- What it does: `completion/complete` suggests values for resource template arguments, up to 100,
  with `total` and `hasMore`, using earlier arguments as context.
- QED today: template `https://qed.so/t/{project}/{name}`; `resources/list` gives the 50 newest; no
  `completions` capability.
- What QED should do: complete `project` and then `name` within it from the name index.
- Severity Low. Effort S.

## 22. One concept DOI per project

- Platform: Zenodo.
- URL: https://zenodo.org/help/versioning
- What it does: a concept DOI represents all versions and resolves to the latest; each version has
  its own DOI; Zenodo recommends citing the version DOI.
- QED today: ADR 0002 gives a DOI to each theorem and each verified project version, none to the
  project as a whole.
- What QED should do: one concept DOI per project with `HasVersion` and `IsVersionOf` relations;
  amend ADR 0002.
- Severity Low. Effort S.

## 23. Keyboard shortcuts

- Platform: pkg.go.dev.
- URL: https://pkg.go.dev/about
- What it does: `?` lists shortcuts, `/` searches, `f` jumps to an identifier, `y` gives the
  canonical URL.
- QED today: none.
- What QED should do: `/` focuses search, `y` puts the permanent address of the current run in the
  address bar, `?` lists them; only when focus is outside a field, with a way to turn them off (WCAG
  2.1.4); within the 4 kB script budget.
- Severity Low. Effort S.

## Considered and not filed

| Idea | Platform | Why not filed |
| --- | --- | --- |
| MSC 2020 classes from source labels (`@[AMS n]`, `formalization.yaml`) | formal-conjectures, zbMATH | Planned in sources.md "Classification". The code still classifies by module path only (`crates/qed-core/src/read/fields.rs`); this is drift for the lead, not a platform gap. |
| Toolchain compatibility per version | Reservoir | Planned: "Warning when the ground moves", "still builds with". |
| Paper pages linked both ways | arXiv, Hugging Face Papers | Planned in product.md, "Papers". |
| Follow, profiles, discussion | Wikipedia talk pages, Erdős problems | Planned in product.md. |
| `SKILL.md` for agents | Prove2Me | Planned ("The QED skill"). |
| Audit a `lake-manifest.json` against QED | npm `audit signatures` | Low until the GitHub App exists; revisit then. |
| Votes on search results | Lean Finder | QED trains no ranker; revisit when ranking needs labels. |
| Statement diff between runs | Wikipedia diffs, GitHub compare | The page already says when a run's statement differed; Low. |
| OAI-PMH | arXiv | DOI metadata reaches harvesters through the registration agency. |
| Provenance panel | npm | The run page already shows source commit, environment, attestation and transparency log entry. |
| Missions, campaigns | Prove2Me | Out of scope by design (product.md, Targets). |

## Not checked

- Moogle: not fetched; it was reported shut down and was left out.
- Palomar's own pages and data repository: the repository needs credentials; a press summary was
  read instead. It adds nothing beyond what registries.md records.
- Software Heritage's API documentation pages answered with a bot challenge; the endpoint is quoted
  from a third-party walkthrough (sofairoa) and the SWHID specification. Authentication and rate
  limits for "Save code now" are not confirmed.
- doc-gen4's exact LaTeX mechanism: the Zulip thread confirms LaTeX in Mathlib docstrings renders,
  not the engine.
