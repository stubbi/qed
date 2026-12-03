# PR #30 round 2: SEO and copy (prefix SEO2)

Head reviewed: `bcc6ea0`. `git fetch origin` at the start and at the end: `origin/integration` is still `bcc6ea0`.
Verdict: 0 Critical, 0 High, 6 Medium, 9 Low.

## Method

- Built `qed-web` and `qed-worker` from `/home/claude/qed-int` into the shared target directory.
- Ran my own Postgres 16 on a Unix socket (port 55459) and `qed-web` on port 8453.
- Seeded through the engine. The worker used the `envs-r1` files (with the duplicate ids removed) and the `qed-export-*-r1` builds:
  - `qed-worker migrate`.
  - `submit-project --local --environment v4.36.0-core` for the demo project and for a renamed copy. The copy was set `private` before the drain.
  - Five pairs from the corpus fixtures, queued as engine candidates:
    - the good pair on v4.33.1-core and on v4.36.0-core;
    - the disproof pair on v4.36.0-core and on v4.33.1-core;
    - the good pair once more in a project of its own, to delist it later.
  - A repository holding a challenge file and a solution file, submitted as a repository. This shows what the copy's advice leads to.
  - `drain`. Then the delist pair was checked again in the same environment id, with `con-ron` replaced by `/usr/bin/false`. The theorem went to `failed`.
  - `sign-head` and `verify-log`: "9 entries; every link and every stored attestation checks", signature valid.
- Checked the theorem pages, run pages, sitemaps, feeds, `/index.md`, `llms.txt`, `server.json`, badges, preview images, JSON-LD, the markdown copies, `/data/theorems.jsonl`, REST and MCP.
- Crawled 39 routes for status, robots meta, `X-Robots-Tag`, title, description, canonical URL, JSON-LD types and gzip size.
- Ran the theorem page's "Check it yourself" commands for `Demo.add_comm'` in `sh`.
- Took one Chrome screenshot of the v4.33.1 disproof page at 1280 px.
- Evidence is kept in `/home/claude/qed-review/pr30/seo2-evidence/`:
  - `disproof-433-1280.png`, `og-disproof-433.png` and `disproof-436.html`;
  - `delisted.html` and `delisted-api.json`;
  - `project-disproofs-436.md` and `project-demo.md`;
  - `find-statement.txt` and `pairrepo-run.json`.

## Round 1 findings in this lens

| Finding | State at bcc6ea0 |
| --- | --- |
| SEO-1 (Critical) disproof shown as proof | Fixed on almost every surface: the title, h1, lead, description, JSON-LD, OG card, feed, `/index.md`, theorem `.md`, the badge SVG ("QED: disproved"), the API and MCP `get_theorem` (`polarity`, `note`, statement `theorem QED.disproof : ¬∀ (n : Nat), n = 0`), the export, and search. Still wrong in four places: the badge `<img>` alt on the theorem page (SEO2-1), the project markdown, the MCP resource list (SEO2-3), and the skill (SEO2-4). |
| SEO-2 (High) empty pair statements | Fixed. Every pair page, description, OG card, feed entry and JSON-LD `text` shows the statement. |
| SEO-3 (High) no notation; matcher misses normal spellings | Notation: fixed (`∀ (a b : Nat), a + b = b + a`, `∃ n, n > 5`). The theorem statements match Lean's `#check @` output. Matcher: still misses for statements without a long identifier, even the API's own example (SEO2-2). |
| SEO-4 (Medium) "six kernels" | Fixed in the copy: no public surface claims six kernels for every run. The verdict line, `strip_label`, strips and OG cards count counted kernels and mark advisory ones. The advisory count is one short on v4.33.1 (SEO2-7). |
| SEO-5 (Medium) pair-as-text offered | Fixed as asked: nothing offers it, and every refusal says so. The replacement advice is misleading (SEO2-5). |
| SEO-6 (Medium) `'` in check commands | Fixed. The commands for `Demo.add_comm'` ran in `sh`. They wrote a three-line `Check.lean`, and Lean printed `Demo.add_comm' : ∀ (a b : Nat), a + b = b + a` and `'Demo.add_comm'' does not depend on any axioms`. The attestation hash equals the page's value `6b51cef0…`. |
| SEO-12, SEO-16 (Low, claimed fixed) | Fixed. `/witness` no longer contradicts itself. `/api.md` and `/mcp.md` list every route and tool. |
| SEO-11 (Low, part claimed fixed) | About explains the declined mark. The new advisory mark has no key (SEO2-8). |
| SEO-9 (Low, not in lows.md) | Partly holds (SEO2-13). |
| SEO-7, 8, 10, 13, 14, 15, 17, 18 | Listed as open in `lows.md`. They still hold, and I do not raise them again. SEO2-11 adds new instances of SEO-17. |

## Medium

**SEO2-1. On a disproof's page, the badge image's text alternative says "QED: verified".**

- Where: `web/templates/theorem.html:184`, `alt="QED: {% if conditional %}conditional{% else %}verified{% endif %}"`. Also the rail at `theorem.html:198`: Status "Verified".
- What is wrong:
  - The badge SVG says "QED: disproved".
  - `theorem.rs:525` builds `badge_alt` ("Disproof verified by QED") for the Markdown and HTML snippets. The `<img>` on the page does not use it.
  - Screen readers, and anyone reading the alt text, get the claim that SEO-1 removed everywhere else: the refuted statement is "verified".
  - This fails WCAG 1.1.1: the alt text says the opposite of the image.
  - `tests/disproof.rs` does not check the page's `<img>`.
- Evidence:
  - `curl -s /t/disproofs-436/QED.Statement.main` contains `<img src="…/badge/disproofs-436/QED.Statement.main.svg" alt="QED: verified" height="20">`. The same page's Markdown snippet reads `[![Disproof verified by QED](…)]`.
  - `curl -s /badge/disproofs-436/QED.Statement.main.svg` gives `aria-label="QED: disproved"`.
  - Saved as `seo2-evidence/disproof-436.html`.
  - A pair cannot be conditional: `analysis.rs:275-288` refuses any axiom outside the standard three. So the alt text and the rail are the only places to fix.
- Smallest fix:
  - Use `badge_alt` in the template's `<img>`.
  - Show "Disproof verified" as the rail's status.
  - Add both to `tests/disproof.rs`.

**SEO2-2. "Has this been proved already?" says "No match" for statements that QED lists, when they are written another way. The site's own example fails.**

- Where:
  - `crates/qed-core/src/read/statement.rs:153`: the shape spells `Nat` as `ℕ`.
  - `read/search.rs:546-552`: the words for the full-text query come from the shape. When the list is empty, the loop stops and no candidates are fetched.
  - `read/search.rs:603-620`: a word needs at least three alphanumeric characters.
  - The result shows on REST, MCP `find_statement` and `/search?mode=statement`.
- What is wrong:
  - Many statements have no name of three or more letters besides `Nat`, `Int`, `Prop` and the like. Their shape gives no words, so only the exact stored text matches.
  - The copy promises that "spellings such as Nat for ℕ" and bound variable names "do not count": see the find answer, the search form hint, `api.md` and `SKILL.md`.
  - The site's own examples fail against a registry that lists the statement three times:
    - the `parsed: false` answer: "Give a Lean statement, such as (n : ℕ) : n + 0 = n";
    - the `bad_request` next step: "theorem t (n : ℕ) : n + 0 = n".
  - No "similar" result is offered either.
  - This is the matching half of round 1's SEO-3. The fix commit marks SEO-3 as fixed.
- Evidence (`seo2-evidence/find-statement.txt`):
  - `statement=theorem t (n : ℕ) : n + 0 = n` and `(n : ℕ) : n + 0 = n`: "No match", `exact: []`, `similar: []`.
  - `statement=∀ (n : Nat), n + 0 = n`: "Probably", with three exact items (`attacks-433`, `attacks-436` and `delisted-436`, all before the delisting).
  - `theorem x (a b : ℕ) : a + b = b + a`, `∀ (a b : ℕ), a + b = b + a` and `∀ a b : Nat, a + b = b + a`: "No match". `∀ (a b : Nat), a + b = b + a`: "Probably" (`Demo.add_comm'`).
  - `theorem t (p : Prop) : p ∨ ¬p`: "No match", although `Demo.em'` states `∀ (p : Prop), p ∨ ¬p`.
  - With a long name the matcher works: `theorem t (l : List ℕ) : List.reverse (List.reverse l) = l` gives "Probably" (`Demo.reverse_reverse'`).
- Smallest fix:
  - Store an MD5 of each declaration's shape when it is recorded, and look the shape up by equality before the word search. Or, as a minimum, map `ℕ ℤ ℚ ℝ ℂ` back to `nat int rat real complex` in `words`.
  - Add a test: `theorem t (n : ℕ) : n + 0 = n` must find a stored `∀ (n : Nat), n + 0 = n`.

**SEO2-3. The project markdown and MCP's resource list drop the disproof label and the status. The project markdown also drops the date.**

- Where:
  - `crates/qed-web/src/pages/browse.rs:303-305`: `/p/{slug}.md`, and the project page with `Accept: text/markdown`.
  - `crates/qed-web/src/mcp.rs:750-760`: the `resources/list` description.
- What is wrong:
  - The project markdown lists every entry as `- [name](url): \`type\`` under "N verified theorems". There is no status and no date.
  - So a disproof appears under the bare name of the statement it refutes.
  - A conditional theorem appears as plain verified.
  - MCP resource descriptions say "Verified by QED on …" for disproofs and for conditional theorems alike.
  - This breaks the AGENTS.md Rules line: every page and API response that shows an entry shows its status and the date of the run behind it.
  - It leaves two of the surfaces that SEO-1's fix was to cover. `llms.txt` tells agents to "add `.md` to a theorem or project address".
- Evidence:
  - `curl -s /p/disproofs-436.md` gives `1 verified theorems. Source: Attack corpus.` and `- [QED.Statement.main](…/t/disproofs-436/QED.Statement.main): \`¬∀ (n : Nat), n = 0\``.
  - `curl -s /p/local-demo-d6cc1fac0ef7.md` lists `Demo.uses_axiom` with no "conditional" and no dates.
  - MCP `resources/list`: `name "QED.Statement.main"`, `description "Verified by QED on 3 Dec 2026. ¬∀ (n : Nat), n = 0"`. For `Demo.uses_axiom`: `"Verified by QED on 3 Dec 2026. ∃ n, n > 5"`.
  - Saved as `seo2-evidence/project-disproofs-436.md` and `project-demo.md`.
- Smallest fix:
  - Use `render::record_title`, the status word ("verified", "verified, conditional", "disproof verified") and `last_verified_at` in both places.
  - Extend `tests/disproof.rs` to cover the project `.md` and `resources/list`.

**SEO2-4. The skill and the API and MCP docs never mention disproofs. The skill's reporting template turns a disproof into "QED verified <refuted name>".**

- Where:
  - `skill/qed/SKILL.md`: status table at lines 63-71, "Always state the status" at 73, "Reporting to a person" at 108-114.
  - `docs/mcp.md` and `docs/api.md`.
- What is wrong:
  - A disproof record has `status: "verified"` and `name: "QED.Statement.main"`, the refuted statement.
  - The skill tells an agent to state the status, and gives the template "QED verified `X` in … on …; every kernel that counts … accepted it".
  - An agent that follows it reports the false conjecture as verified.
  - `polarity` is described only in the generated output schema. The skill, which was rewritten in this PR (AGT-12), does not name it.
- Evidence: `grep -n "polarity\|disproof\|negation" skill/qed/SKILL.md docs/mcp.md docs/api.md` finds nothing. Meanwhile MCP `get_theorem {"project":"disproofs-436","name":"QED.Statement.main"}` returns `status verified`, `polarity disproof`, `name QED.Statement.main`.
- Smallest fix:
  - Add a row or a line: "When `polarity` is `disproof`, the record refutes `name`. Report 'QED verified a disproof of X' and quote `statement`, which is the negation."
  - Add the same in `docs/api.md` and `docs/mcp.md`.
  - Have `tests/openapi.rs` require the word `polarity` in the skill.

**SEO2-5. The advice that replaced pair submission leads to a check that never compares the solution with the challenge. The same page then promises that comparison.**

- Where:
  - `web/templates/submit.html:37`, then `:48` ("What QED checks: For a pair, that the solution proves each statement of the challenge as it was written…").
  - The `not_supported` next step: `submit.rs:382`, `api.rs:1517-1519` and `mcp.rs:358`.
  - `skill/qed/SKILL.md:48-50` and `docs/api.md:148`.
- What is wrong:
  - "Push both files to a public repository and submit the repository" makes a project build: `submit.rs:349` writes `spec.kind: "project"`.
  - A project build has no comparator step. Each theorem is checked against its own statement.
  - A person or agent who follows the advice is told by the same page, two sections below, that QED checked the solution against the challenge. It did not.
- Evidence:
  - A local repository with `Pair/Statement.lean` (`theorem main : ∀ n : Nat, n = 0 := sorry`) and `Pair/Proof.lean` (`theorem QED.solution : ∀ n : Nat, n = 0 → n = 0`) was submitted as a repository.
  - Its run's steps: `Fetch: source, Build: project, Export: project, Analyze, Kernel ×6, Seal`. There is no `Compare` step (`seo2-evidence/pairrepo-run.json`).
  - `/t/local-pairrepo-…/QED.solution` is listed "Verified" with its own weaker statement. `/t/local-pairrepo-…/QED.Statement.main` says "Its proof uses sorry, so QED does not list it."
- Smallest fix: say what happens. For example: "QED checks a repository as a project: each theorem against its own statement. It does not compare a solution with a challenge. Check that your solution states the challenge's statement." Or drop the advice until the worker takes pairs.

**SEO2-6. A delisted theorem's REST and MCP record says every kernel accepted, including the kernel whose rejection delisted it.**

- Where:
  - `crates/qed-core/src/read/theorems.rs:390-391` and `404-405`, read by `api.rs:746` and MCP `get_theorem`.
  - The delisting update at `crates/qed-core/src/db/record.rs:319-330` changes `status` and `latest_verification_id` but not `latest_declaration_id`.
- What is wrong:
  - The record joins the failed run (`v`) with the old passing declaration (`d`). It lays that declaration's own verdicts over the run's.
  - So con-ron's `rejected` in the failed run shows as `accepted`.
  - The record claims `kernels_accepted: 6` of `kernels: 6` next to `status: failed` and a `verification` whose result is `fail`.
  - SKILL.md tells agents that "`kernels_accepted` of `kernels` and `kernel_verdicts` say which kernels accepted it".
  - The page itself (`theorem_unlisted.html`) shows no kernels, so only agents see this.
- Evidence: `GET /api/v1/theorems/delisted-436/QED.Statement.main` gives:
  - `status failed`, `listed false`, `verification.result fail`;
  - `kernels_accepted 6`, `kernels 6`;
  - `kernel_verdicts`: all six `accepted`, con-ron among them;
  - `runs[0]` (the same failed run): `con-ron rejected`.
  - In the database, the failed run's `kernels` has `{"name": "kernel:con-ron", "verdict": "rejected"}`. Saved as `seo2-evidence/delisted-api.json`.
- Smallest fix:
  - Use `d.kernels` only when `d.verification_id = t.latest_verification_id`, or move `latest_declaration_id` along with the delisting.
  - Add a test in `tests/visibility.rs` or `tests/disproof.rs` for a delisted record.

## Low

**SEO2-7. On v4.33.1, the page says four advisory kernels ran, but five did, and one advisory verdict is never shown.**

- Where:
  - `crates/qed-core/src/read/kernels.rs:116-130`: a counted kernel replaces an advisory one of the same kind.
  - The test at `kernels.rs:270-291` asserts "4 advisory kernels also ran" for seven kernels.
  - `web/templates/parts/legend.html:7` ("One mark per kernel of the run") and `about.html:24` ("one of them stands for each kernel of the run").
- What is wrong:
  - `lean-default-4.36` runs, and its verdict is dropped from the theorem page, the strip label, the OG card, and the API and MCP `kernel_verdicts`.
  - If it rejected, only the run page would show it.
- Evidence:
  - The run `f79b3189` has seven kernel steps (`Kernel: lean-4.33.1 … con-ron-4.36`).
  - The theorem page says "2 of 2 counted kernels accepted; 4 advisory kernels also ran".
  - `kernel_verdicts` has six items. `kernels_advisory` is 4.
- Fix: count advisory kernels from the record, not from the six slots. Say how many are not drawn, or list the extra kernel under the strip.

**SEO2-8. The faint advisory mark has no key.**

- `parts/legend.html` sits on the home, project, field, source and search pages, and `about.html:24` explains the marks. Both describe five states and not the faint one (`site.css:86` `.k.adv { opacity: .4 }`, and 0.35 on preview images).
- On v4.33.1, the environment of the largest library, four of six marks are faint.
- AGENTS.md "Brand" still defines three states. This continues SEO-11.
- Fix: add "faint: advisory, shown and not deciding" to the legend and to About. Record the states in Brand.

**SEO2-9. Agents are told about "a submitted pair's sources", which nothing can create now.**

- Where: `openapi.rs:190-191`, `mcp.rs:192` and `mcp.rs:318` (`get_run_file`), `api.rs:1094` and `1126`, `docs/api.md:22`, and the `candidate_has_files` branch of the check commands at `theorem.rs:803-806`.
- Pair submissions are refused, so `Challenge.lean` and `Solution.lean` never exist. `GET …/files/Challenge.lean` answers "Its files are: spec.json, environment.json."
- Fix: drop the clause until pairs run.

**SEO2-10. A project whose only theorem was delisted stays indexable, and its page reads oddly.**

- `/p/delisted-436` answers 200 with no robots meta.
- The description reads "0 verified theorems from Delisted 4.36, checked by QED with independent kernels."
- The facts read "First and last run: not recorded to not recorded" (`project.html:10`).
- Sources with no theorems are noindexed (`browse.rs:633`). Projects are not (`browse.rs:343`).
- The page is correctly absent from the sitemap.
- Fix: noindex a project with no listed theorem, and word its empty dates.

**SEO2-11. More number and word-order slips of the SEO-17 kind, in surfaces this PR touched.**

- "1 theorems are listed": `llms.txt` (`seo.rs:288`) and `/index.md` (`home.rs:147`).
- "1 verified theorems":
  - the project `.md` (`browse.rs:303`);
  - the project description and JSON-LD (`browse.rs:318`);
  - the project OG card (`og.rs:223`);
  - `s.md` (`docs.rs:350`).
- The feed summary reads "Verified, conditional by QED on 3 Dec 2026" (`seo.rs:223` with the format at `:236`).

**SEO2-12. Definitions are printed as Lean would not print them.**

- The `Demo.double_add` page shows, under "Definitions it uses", `def Demo.double : ∀ (n : Nat), Nat`. Lean 4.36 prints `Demo.double : Nat → Nat` (`#check @Demo.double`, run in the cloned demo).
- The cause is `pretty.rs:591-595`: it writes `∀` for a named binder whose body does not use it, unless its type is a proposition. Lean writes `→` there.
- Theorem statements are unaffected.
- Fix: print `→` when the binder is unused and the whole type is not a proposition. Add a definition to the `#check` comparison in `tests/statements.rs`.

**SEO2-13. The delisting promises are still wider than the engine (SEO-9 partly holds).**

- `about.html:44` answers "What happens when Lean or Mathlib changes?" with "If a later run fails, the theorem stops being listed".
- `theorem.html:189`: the badge "changes if a later run stops passing".
- `record.rs:319-330` delists only after a failed re-check of the same subject in the same environment. A failing run on a new release or in another environment leaves the listing as it is.
- Fix: "If a re-check of the same commit in the same environment fails, QED stops listing the theorem."

**SEO2-14. `docs/distribution.md` still drafts "six kernels" copy for publication.**

- Lines 146, 215, 250, 253, 281, 303, 325-330 and 352-354 hold the llms.txt, MCP registry, listing and post drafts.
- They contradict About and the served `server.json` ("independent kernels"). The doc is internal, but these drafts are meant for publication.
- Fix: reuse About's wording.

**SEO2-15. For a pair, the record's file and line point at the challenge's `sorry` line, even for a disproof whose statement comes from the solution.**

- The API's `file: "QedStatement.lean"` and `line: 2` give that position. So does "Proof source: QedStatement.lean, line 2" on a pair page without upstream paths.
- On the disproof page, that line is `theorem main : ∀ n : Nat, n = 0 := sorry`, beside the statement `theorem QED.disproof : ¬∀ (n : Nat), n = 0`.
- Catalogue pairs with upstream paths show the statement file and the proof file on the page instead. Their API `file` and `line` still point at the challenge.
- Fix: for a disproof, give the solution's file. Or label the position "Challenge statement".

## Passed

- **Delisted theorem.** `/t/delisted-436/QED.Statement.main`:
  - It answers 200 with `<meta name="robots" content="noindex, follow">` and `X-Robots-Tag: noindex, follow`. The title is "QED.Statement.main (not listed)". The page says which re-check failed and links the run.
  - It is gone from `/sitemaps/theorems-1.xml`, `/feed.xml`, the project feed, `/index.md`, `/data/theorems.jsonl` and the list API.
  - Its badge says "QED: not verified" with `X-Robots-Tag: noindex`. Its preview image falls back to the site card.
  - Its `.md` address returns the noindexed HTML.
- **Head metadata.**
  - Every 200 HTML page has a title that names the thing, a description and a canonical URL.
  - JSON-LD parses on every page. Theorem pages are CreativeWork and SoftwareSourceCode, with BreadcrumbList.
  - Noindex is on runs, log entries, `/status`, search, unlisted theorems and every 404.
  - Private records answer 404. The private run shows in the log as "Private run".
- **Statements.** Pair pages show statements with notation (`∀ (n : Nat), n + 0 = n`). The conditional one shows `∃ n, n > 5`. No empty statement anywhere.
- **Six kernels.** No public surface says six kernels for every run: templates, page builders, `llms.txt`, `server.json`, OG cards, OpenAPI, MCP, README and skill. `grep "six kernels"` finds only `about.html` and `submit.html`, both qualified by Lean version.
- **Pairs as text.** Refused on the site, REST (`not_supported` 422) and MCP, each with a next step. No surface offers it.
- **Words.** No banned word, exclamation mark or emoji in the changed templates, web code, skill, README, `docs/api.md` or `docs/mcp.md`. The only em dash in the diff is in a test's `eprintln!`. Headings are in sentence case.
- **Statement fidelity.** "solves", "true" and "proves the conjecture" appear only in About's question and the axiom note, and both are correct. The disproof wording ("the negation of X's statement") matches what Lean checked.
- **No other registry is named on a public surface.** I grepped `web/`, `crates/qed-web/src` (development fixtures aside), `skill/`, the README, `docs/api.md`, `docs/mcp.md` and the new issue template. The issue form names no one.
- **Errors.** Every REST and MCP error I triggered has a code, a message and a next step: 11 REST routes, the witness POST, `check`, and MCP `get_theorem` and `submit_pair`.
- **Brand.** The ∎ square is used only in the wordmark, lead end marks, empty and loading states (`run.html`'s new "No step has started yet."), strips, badges and cards. Declined marks are half filled and explained on About.
- **Weight.** Theorem pages are 4.7 to 5.4 kB gzip. The largest run page is 13.7 kB. CSS is 5.9 kB and JS 2.8 kB gzip (1.8 kB in round 1), with one stylesheet and one script. All within the 50 kB budget.

## Not checked

- 390 px, the dark theme, the keyboard and a screen reader: that is the people lens. I took one 1280 px screenshot.
- A 500 error, IndexNow, and sitemaps at scale.
- A real catalogue pair with `upstream` paths, and a pair on a registry with DOIs and reviews turned on.

## Commands and results

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse origin/integration` (start and end) | `bcc6ea0b…` both times |
| `cargo build --locked -p qed-web -p qed-worker` (shared target, the brief's settings) | ok, after waiting 6 min for the lock |
| `initdb`, `pg_ctl start` on `/tmp/seo2/pg`, port 55459, socket only | ok |
| `qed-worker migrate`; `submit-project --local` ×2 | First pass "enqueued 1" ×2, then skipped with "QED could not tell which Lean toolchain this needs; it checks …". Submitted again with `--environment v4.36.0-core`: ok |
| five pair candidates and jobs inserted as the engine's `ingest::store` writes them; `drain` | all five pass; demo: 6 verified, `Demo.uses_axiom` conditional, `Demo.todo` incomplete; the private copy passes |
| the repository with a challenge and a solution, `submit-project --local`; `drain` | project run with no Compare step; `QED.solution` listed |
| delist pair checked again with `QED_ENVIRONMENTS` holding a `con-ron` of `/usr/bin/false`; `drain` | run `fail`: "kernel:con-ron: the kernel rejected it (exit 1)"; theorem `failed` |
| a pair with `native_decide` in the solution | `fail`: "analyze: axioms outside the permitted set" (pairs are never conditional) |
| `sign-head`; `verify-log` | "9 entries; every link and every stored attestation checks"; signature valid |
| `crawl.py` on 39 routes | the table summarised under Passed |
| `curl` on robots, sitemaps, feeds, `/index.md`, `llms.txt`, `server.json`, badges, `/og/t/…`, `.md` copies, export, `/api.md`, `/mcp.md` | as quoted |
| `statements/find` with 14 spellings | as in SEO2-2 |
| MCP `tools/call get_theorem`, `search_theorems`, `submit_pair`; `resources/list`; `resources/read` | as quoted |
| the page's check commands for `Demo.add_comm'` in `sh`; `lake env lean` with `#check @Demo.double` | as in the round 1 table and SEO2-12 |
| `google-chrome --headless=new --screenshot` at 1280 px | `seo2-evidence/disproof-433-1280.png` |
| greps: banned words, em dashes, `six kernels`, registry names, pair copy, `polarity` | as stated |
| cleanup | stopped my `qed-web` (PID 15556) and my Postgres; deleted `/tmp/seo2` (86 MB). Evidence kept: 288 kB |

not clean
