# PR #30 round 1: SEO and copy (prefix SEO)

Head reviewed: `60bb558`. `git fetch origin` showed `origin/integration` still at 60bb558.
Verdict: 1 Critical, 2 High, 3 Medium, 12 Low.

## Method

- Scratch worktree at 60bb558. Shared target dir. Own Postgres 16 on port 55477. qed-web on port 8463, with metrics on port 8464.
- Seeded through the engine, as docs/integration.md "End to end" describes:
  - `qed-worker migrate`;
  - `submit-project --local` for the engine's demo project, plus a private copy (candidate and project set to `private` before the drain);
  - the corpus's good pair on v4.36.0-core and on v4.33.1-core;
  - then, to check edge cases, the corpus's `disproof` pair in its own project and the `wrong_statement` pair against the listed good pair;
  - `drain` with the local executor (bwrap), then `sign-head` and `verify-log` ("5 entries; every link and every stored attestation checks").
- One registered DOI row and two valid model reviews were inserted by SQL for `Demo.add_comm'`, because both features are off by default.
- Crawled 50 routes with a script. For each route it records the status, X-Robots-Tag, title, description, canonical, robots meta, DC, `citation_*`, hreflang, OG, HTML comments and JSON-LD (parsed), plus the size compressed with Brotli.
- Also checked: robots.txt, sitemaps, feeds, llms.txt, server.json, opensearch, the manifest, badges, Open Graph images, markdown copies, the exports and the OpenAPI document. The database was stopped once to see the error responses.
- Evidence kept in `/home/claude/qed-review/pr30/seo-evidence/`: `og-disproof.png`, `og-pair433.png`, `og-cond.png` and `disproof.html`.

## Critical

**SEO-1. A disproof is listed as "Verified" under the name of the statement it refutes.**

- Where: `crates/qed-core/src/db/record.rs:280-295`, `crates/qed-verify/src/pipeline.rs:1572-1588`, and every surface that shows a theorem.
- What is wrong:
  - For a pair, `record` upserts the theorem under `p.target`, the challenge's name, with `status` verified. It links it to the solution's declaration.
  - The site, the API, MCP, the feeds, the badge and the OG image never read `polarity`. `grep -rn polarity crates/qed-web/src web/templates crates/qed-core/src/read` finds it only in `seed.rs`.
  - So a passing disproof of a false conjecture is published as that conjecture, "Verified by QED". It is indexable and in the sitemap.
  - This is the opposite of what Lean checked. It breaks principle 2 and the Rules line on "solves", "proves the conjecture" and "true".
  - The largest pair source has disproofs. Its spec lists `OMA.disproof` among the candidates.
- Evidence:
  - The corpus fixture `disproof/Statement.lean` is `/-- A false claim: every natural number is zero. -/ theorem main : ∀ n : Nat, n = 0 := sorry`.
  - The solution proves `¬ (∀ n : Nat, n = 0)`. The run passed: `select slug,status,kind,polarity from theorems` gives `attack-disproofs/QED.Statement.main | verified | pair | disproof`.
  - `/t/attack-disproofs/QED.Statement.main` answers 200 with no robots meta. It reads "Verified by QED on 2 Dec 2026. 6 of 6 kernels accepted." and shows the statement `theorem QED.Statement.main :`. Saved as `seo-evidence/disproof.html`.
  - The page is in `/sitemaps/theorems-1.xml` and `/feed.xml` (`<summary>Verified by QED on 2 Dec 2026. Lean statement: </summary>`). It is the first item of `/index.md`.
  - The badge `aria-label="QED: verified"`. The OG card says "Verified by QED on 2 Dec 2026" (`seo-evidence/og-disproof.png`).
  - `GET /api/v1/theorems/attack-disproofs/QED.Statement.main` returns `status: verified`, `name: QED.Statement.main`, `statement: "theorem QED.Statement.main : "`, and no `polarity` field.
- Smallest fix:
  - Never list a disproof under the target's name as "Verified". Either list it under the solution's name with the statement `¬ <target type>`, or label it "Disproof of <target>" everywhere. That covers the page header, title, description, JSON-LD, feed, badge, OG image, API, MCP and export.
  - Add a test that a passing disproof never yields "Verified" beside the target's statement.

## High

**SEO-2. Every pair theorem is published with an empty Lean statement.**

- Where: `crates/qed-verify/src/pipeline.rs:1585` (`type_text: String::new()`), shown through `crates/qed-web/src/pages/theorem.rs:524-530` and `seo.rs:230`.
- What is wrong:
  - The page's central claim, "QED checked this Lean statement", sits under an empty statement.
  - The meta description, feed summary, markdown, MCP resource, JSON-LD `text`, OG card and export line all lack the statement.
  - This breaks principle 2 ("QED shows exactly what Lean checked") and the "understands it in one read" goal. Every pair from the largest pair source would look like this.
- Evidence:
  - `/t/attacks/QED.Statement.main` (good pair, v4.33.1) shows `theorem QED.Statement.main :`.
  - Its description is `QED.Statement.main in Attack corpus, verified by QED on 2 Dec 2026. Lean statement:`.
  - The database row: `attacks/QED.Statement.main | QED.solution | theorem | (empty type_text) | QedSubmission`.
  - The OG card shows no statement (`seo-evidence/og-pair433.png`).
- Smallest fix:
  - Record the target's display type for a pair from the challenge export's `--describe` output (with `¬` for a disproof).
  - Add a site test that no listed theorem renders with an empty statement.

**SEO-3. Statements are shown without Lean notation, and "Has this been proved already?" misses them when they are written normally.**

- Where: `deploy/lean/qed-export/QedExport.lean.in:40-53` (`pp.fullNames true` with `Meta.ppExpr` in a bare `CoreM`), shown on every theorem surface.
- What is wrong:
  - Pages, descriptions, OG cards, feeds, JSON-LD and the export show the exported term without notation.
  - The text matcher therefore only matches that raw form.
  - The copy promises that notation is set aside. See `web/templates/api.html:13`, `web/templates/mcp.html:18`, the search hint in `web/templates/search.html:16`, `docs/api.md:14` and `docs/mcp.md:31`.
- Evidence:
  - The `Demo.add_comm'` page shows `theorem Demo.add_comm' : ∀ (a b : Nat), Eq (instHAdd.hAdd a b) (instHAdd.hAdd b a)`. Its description and OG card show the same (`og-addcomm` in the run).
  - `Demo.uses_axiom` shows `Exists fun n => GT.gt n 5`.
  - `GET /api/v1/statements/find?statement=∀ (a b : Nat), a + b = b + a` answers "No match …".
  - The same query with `Eq (instHAdd.hAdd a b) (instHAdd.hAdd b a)` answers "Probably …" with `Demo.add_comm'`.
  - The `/search?mode=statement` form gives the same "No match" for `theorem x (a b : Nat) : a + b = b + a`.
- Smallest fix:
  - Pretty-print with Lean's default options, as `#check` does, before storing `type`.
  - Add a test that `Demo.add_comm'` is stored as `∀ (a b : Nat), a + b = b + a`.
  - Until then, drop "notation is set aside" from the copy.

## Medium

**SEO-4. "Six kernels" is claimed site-wide, but the v4.33.1 profile counts two kernels and runs four or five as advisory.**

- Where:
  - `web/templates/layout.html:89` (footer, every page), `home.html:16`, `about.html:6`, `about.html:12`, `about.html:24`, `data.html:17`, `submit.html:6`, `submit.html:46` and `theorem_unlisted.html:13`.
  - `crates/qed-web/src/pages/browse.rs:318` (project description: "checked by QED with six kernels"), `pages/home.rs:74`, `pages/home.rs:147`, `pages/docs.rs:284`, `pages/docs.rs:293` and `pages/submit.rs:57`.
  - `seo.rs:282` (llms.txt), `mcp.rs:245`, `mcp.rs:573` and `mcp.rs:730` (server.json: "re-checked in six kernels"), `og.rs:169` and `og.rs:217`, and `openapi.rs:63`.
  - `README.md:4`, and `skill/qed/SKILL.md:107` ("all six kernels accepted it", in an example about Mathlib).
  - `about.html:28` ("Verified. … every kernel accepted").
- What is wrong:
  - `env-v4.33.1-mathlib` and `v4.33.1-core` count `lean-4.33.1` and `lean4lean-4.33.1` only. The five v4.36 kernels are advisory.
  - The theorem page's verdict line counts advisory kernels as accepted: `theorem.html:18`, and `pages/mod.rs:201` `strip_label`.
  - Strips and OG cards draw advisory squares like counted ones.
  - Mathlib, the largest project, runs on this profile. The site overstates the checks behind most entries. Principles 1 and 4 apply.
- Evidence: the `/t/attacks/QED.Statement.main` page (run on v4.33.1) reads "6 of 6 kernels accepted". Its kernel list shows four rows marked "advisory". Its OG card has six identical filled squares (`seo-evidence/og-pair433.png`).
- Smallest fix:
  - Reuse the accurate sentence at `theorem.html:51`: "every kernel that counts for its Lean version, at least two independent".
  - Count only counted kernels in the verdict line ("2 of 2 counted kernels accepted; 4 advisory kernels also ran").
  - Mark advisory squares in strips and cards.

**SEO-5. Pasting a challenge and a solution is offered on the main surfaces but refused.**

- Where: the intro at `web/templates/submit.html:6`, the meta description at `pages/submit.rs:57`, and `seo.rs:290` (llms.txt: "a repository and commit, or a challenge and a solution").
- Also:
  - `pages/docs.rs:287`: api.md shows `{"kind": "pair", "challenge", "solution"}`.
  - `pages/docs.rs:293`: submit.md lists "MCP: submit_repository, submit_pair".
  - `api.html:24`, `mcp.html:27` ("submit_pair Queue a challenge and a solution"), `openapi.rs:127` (summary) and `api.rs:1177`.
- What is wrong:
  - The same submit page says "or send a challenge and a solution" and, two paragraphs later, that QED does not run them.
  - Agents reading llms.txt, the markdown copies or OpenAPI are told the feature exists.
  - The refusal is known ("What remains"). The copy that still offers it is not.
- Evidence: `POST /submit kind=pair` renders the intro "Send a Lean project … or send a challenge and a solution" above the error "QED does not run a challenge and a solution pasted as text yet." `POST /api/v1/submissions {"kind":"pair",…}` answers `invalid`/`not_supported`.
- Smallest fix: remove the pair option from these strings until the worker supports it. `mcp.rs:257` already describes `submit_pair` correctly.

**SEO-6. "Check it yourself" writes a broken `Check.lean` for any Lean name with a prime.**

- Where: `crates/qed-web/src/pages/theorem.rs:815`.
- What is wrong:
  - The name is placed inside a single-quoted `printf` string.
  - Primed names are common in Mathlib.
  - Reproduction commands are principle 4.
- Evidence:
  - The `/t/local-demo-0e0e3daf11d9/Demo.add_comm'` page shows `printf 'import Demo.Basic\n#check @Demo.add_comm'\n#print axioms Demo.add_comm'\n' > Check.lean`.
  - Run in bash, it writes `import Demo.Basic` and `#check @Demo.add_commn#print` and nothing more.
- Smallest fix:
  - Quote the name for the shell (or use a heredoc with a quoted delimiter).
  - Add a test with a primed name.

## Low

**SEO-7. "Source code" links to a private repository on every page.**

- Where:
  - The footer at `layout.html:102`.
  - `about.html:36` ("QED's own code is released under the Apache-2.0 licence at https://github.com/stubbi/qed").
  - The Organization `sameAs` at `pages/mod.rs:70`.
  - The default in `config.rs:138`.
  - stubbi/cloud `qed-held` `web.yaml` does not set `QED_REPO_URL`.
- Evidence: `gh api repos/stubbi/qed --jq .private` gives `true`.
- Fix: hide the link and the `sameAs` while `QED_REPO_URL` is empty. Make that the default until the repository is public.

**SEO-8. The conditional status line reads as conditional on a date.**

- Where: `theorem.html:14` ("Verified by QED, conditional on 2 Dec 2026") and `og.rs:199` (card: "Verified, conditional on 2 Dec 2026"; `seo-evidence/og-cond.png`). The citations use "conditional on Demo.big".
- Fix: "Verified by QED on 2 Dec 2026, conditional on `Demo.big`."

**SEO-9. The About page and the badge note promise delisting after a failed run, but the engine keeps the listing.**

- Where: `about.html:44` ("If a later run fails, the theorem stops being listed") and `theorem.html:187`. Against `record.rs:271` ("a run that did not pass changes no listing").
- Evidence: the `wrong_statement` pair failed against `attacks/QED.Statement.main`, and the theorem stayed `verified`.
- Fix: describe what the engine does, or change the policy in an ADR.

**SEO-10. Another proof registry is named outside the internal docs that AGENTS.md "Rules" allows.**

- Where: `docs/decisions/0001-model-reviews.md:10` names that registry's paper. `prototype/NOTICE:29` and `prototype/site/js/views-b.js:550,558` name it in a comparison table titled "Where QED sits".
- None of these is served or built into an image.
- Fix:
  - Cite the audit itself in ADR 0001.
  - Remove the prototype's comparison and NOTICE line, or add `prototype/` to the material that leaves the repository before it goes public.

**SEO-11. The kernel strip uses states that the Brand rule and the About legend do not define.**

- Where: AGENTS.md "Brand" defines filled, outlined and struck. The site also draws:
  - "declined" (half-filled, `site.css:84`);
  - "no verdict" (barred);
  - "running".
- `about.html:24` explains four states and omits "declined". Yet con-leche and con-ron show it on conditional theorems and their OG cards.
- Fix: add "declined" to the About legend, and the extra states to AGENTS.md "Brand" (or `docs/web.md`).

**SEO-12. The witness page contradicts itself.**

- Where: `witness.html:5` ("Anyone can be one") and `:13` ("QED does not choose or approve witnesses"). Against `:15` ("Keys are registered by QED's operators for now").
- Fix: say that a witness's key must be registered by QED's operators for now.

**SEO-13. Plain-text error bodies give no next step.**

- Where:
  - "database unavailable": `seo.rs` feeds, sitemaps and log export; `lib.rs` badge and healthz.
  - "no such sitemap" and "no such project": the project feed.
  - "no such file" and "not configured".
- Evidence: with Postgres stopped, `/feed.xml`, `/sitemaps/theorems-1.xml`, `/data/log.jsonl` and `/badge/a/b.svg` answer 503 `text/plain` "database unavailable". HTML pages and the API do say what to do next.
- Fix: one sentence with the next step, such as "Try again in a minute; /status says whether the database is up."

**SEO-14. Two statements in `docs/seo.md` disagree with the code.**

- Line 54 says a feed entry's id "includes the run". `seo.rs:219` uses the theorem URL.
- Line 47 says "a theorem stays in the same file". Theorem ids are `gen_random_uuid()`, and shard bounds are re-cut every 10 minutes by `row_number()` (`read/theorems.rs:253-262`), so theorems near a bound move between files.
- Fix: correct the doc.

**SEO-15. Plain-text citations leave out the DOI.**

- When a DOI exists, the plain-text citation has no DOI (`theorem.rs:492-495`). The test page has BibTeX `doi = {10.82995/qed.2612.k7q2m}`, but the plain text does not.
- ADR 0002 says pages offer BibTeX, RIS and CSL-JSON with the DOI. Only BibTeX exists, and docs/dois.md does not record that gap.
- JSON-LD `identifier` and `DC.identifier` are correct, and there are no `citation_*` tags.

**SEO-16. The markdown copies of the API and MCP docs leave out `find_statement`.**

- `/api.md` (`docs.rs:287`) has no `/statements/find`. `/mcp.md` omits `find_statement`, `list_project_theorems`, `get_step_log` and `get_submission`.
- This is earlier AX-3, still true at this head for the markdown copies. The HTML pages are fixed.

**SEO-17. Small copy defects.**

- "1 verified theorems" (`browse.rs:318`).
- The conditional description runs on without a period: "…GT.gt n 5 Conditional on Demo.big." (`theorem.rs:531`).
- "1 more constants without a QED page".
- JSON-LD emits `"about": null`, `"identifier": null` and `"license": null`. Omit them instead.
- `qed-worker submit-project --source-id submissions` renames the public source from "Submissions" to "submissions" (`main.rs:487` name = id; `registry.rs:18` overwrites `name`). The source page title became "submissions · QED".

**SEO-18. The About page does not mention model reviews (ADR 0001).**

- It says that no page says a statement means what its authors say (`about.html:19`).
- With reviews on, theorem pages show "anthropic claude-x (2026-11-01) says the statement appears to match …".
- The labelling on the theorem page and in the API (`note`, provider, model, version, prompt, date) is correct.

## Passed

- **Head metadata.** Every 200 HTML page has a title naming the thing, a description, a canonical URL on the origin and JSON-LD that parses. Types: WebSite+SearchAction, SoftwareSourceCode, CollectionPage, Dataset, AboutPage, TechArticle, BreadcrumbList and Organization.
  - The witness, submit and search pages carry only the Organization node.
  - There is no hreflang (one language). OG and Twitter tags have generated 1200×630 images.
- **noindex.** Both `noindex, follow` and `X-Robots-Tag` are on:
  - runs, log entries, builds and `/status`;
  - unlisted theorems (`Demo.todo`) and search results;
  - filtered project views and empty fields;
  - every error page.
- **Private and unlisted items.** A private project, theorem or run answers 404. Private and unlisted items are absent from sitemaps, the feeds, `/data/theorems.jsonl` and llms counts. The log export gives `verification_id: null` for the private entry, and a private theorem's badge says "not verified".
- **Status codes.** A run id answers 303 to its verification. A DOI answers 302. Unknown names, namespaces and modules answer 404.
- **Brand and words.**
  - Brand squares appear only in the logo, lead end marks, empty states, strips, the badge, OG cards and beside "Passed".
  - No banned word, em dash or exclamation mark in templates, web code, the skill, the README, the OpenAPI document or the non-research docs. The only grep hit was `pg_advisory_unlock`.
  - Headings are in sentence case.
  - No other registry is named on the site, the API, MCP, OpenAPI, the skill, the README or in HTML comments (there are none).
- **Author text and model reviews.** Author titles and docstrings are labelled. Model reviews name the provider, model, version, prompt version and date, and are called opinions.
- **Weight.** Compressed HTML is at most 11.5 kB (a run page). CSS is 6.2 kB, JS 1.8 kB and the two preloaded fonts 53 kB, against the 50 kB HTML budget.
- **Sitemaps.** The index has one shard. Shards are capped at 50,000 URLs.

## Not checked

- Rendering without JavaScript in Chrome: headless Chrome wrote no screenshot or DOM in this sandbox. The HTML from curl holds the full content, and forms are plain GET or POST.
- A 500 error (only 503 was reachable). A project re-verification that fails. The `unchecked` status. IndexNow. Sitemaps at scale.
- After the lead's disk notice, I removed the scratch files and did not rebuild.

## Commands and results

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse origin/integration` | 60bb5581… |
| `cargo build --locked -p qed-web -p qed-worker` (shared target) | ok |
| `qed-worker migrate`; `submit-project --local` ×2; pairs queued by SQL; `drain` ×3; `sign-head`; `verify-log` | demo pass, private copy pass, good pair pass on both toolchains, disproof pass, wrong_statement fail; "5 entries; every link … checks" |
| `crawl.py` on 50 routes | the table above |
| `curl` on robots, sitemaps, feeds, llms, server.json, badges, og, .md, exports, openapi | as quoted |
| `statements/find` with the plain and the raw statement | "No match" and "Probably" |
| the theorem page's printf command run in bash | broken Check.lean |
| `gh api repos/stubbi/qed --jq .private` | true |
| grep for banned words, em dashes, registry names and `citation_` | as stated |
| Postgres stopped, endpoints probed | 503 responses as in SEO-13 |
| Cleanup | server and Postgres stopped, worktree removed (`git worktree remove --force`), `/tmp/seo` deleted |

not clean
