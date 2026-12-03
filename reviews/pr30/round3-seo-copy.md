# PR #30 round 3: SEO and copy (prefix SEO3)

Head reviewed: `b1165bc`. I ran `git fetch origin` at the start and at the end, and `origin/integration` was `b1165bc` both times. CI run 47022373329 on `b1165bc` passed all four jobs: `rust`, `pipeline`, `image (web)` and `image (worker)`.

Verdict: 0 Critical, 1 High, 3 Medium, 5 Low.

## Method

- I built `qed-web` and `qed-worker` from `/home/claude/qed-int` in the shared target directory, with the brief's settings.
- I ran my own Postgres 16 on a Unix socket (port 55431) and `qed-web` on 127.0.0.1:8431.
- I seeded through the engine with the local executor, `bwrap`, the `envs-r1` files (`env-v4.36.0-core`, `env-test-v4.33.1-core`) and the `-r1` exporters:
  - `migrate`.
  - `submit-project --local --environment v4.36.0-core` for these projects:
    - the demo project;
    - a clone of it, set `private` before the drain;
    - a new project `negdemo`, in two commits. It holds `¬∀ n, n = 0`, `¬∀ n, Neg.P n`, `¬∃ n : Nat, n + 1 = 0`, a `native_decide` theorem, and `1 + 1 = 2` with the docstring "This solves the Collatz conjecture…".
  - Five corpus pairs queued in the engine's candidate format:
    - good on v4.36.0 and on v4.33.1;
    - disproof on v4.36.0 and on v4.33.1;
    - hypothesis (`def main : Prop`) on v4.36.0.
  - `drain`: every run passed.
  - The hypothesis pair checked again in the same environment id, with `con-ron` set to `/usr/bin/false`. The theorem was taken back, `failed`. The worker stopped once during this run. The stale lease was released, and the left run shows as `fault`, "The worker stopped before this run finished."
  - `sign-head` and `verify-log`: "9 entries; every link and every stored attestation checks", signature valid.
- I read the rendered output: 55 routes crawled for status, robots meta, `X-Robots-Tag`, title, description, canonical URL, JSON-LD types and gzip size. I also read the sitemaps, the feeds, `/index.md`, `/llms.txt`, `/api.md`, `/mcp.md`, `/about(.md)`, the theorem and project `.md` views, the badges, the preview images, `/data/theorems.jsonl`, the REST records, `find_statement`, and MCP `initialize`, `resources/list` and the tool descriptions.
- I read the skill, `docs/api.md`, `docs/mcp.md`, ADR 0005 and the changed templates. I grepped every public surface and the round's diff for the banned words, em dashes, exclamation marks and other registries' names.
- Evidence is in `/home/claude/qed-review/pr30/seo3-evidence/`:
  - `find-statement.txt`;
  - `search-int-exists.html`, `search-q-int-exists.html` and `search-q-fin2.html`;
  - `taken-back-api.json` and `taken-back.html`;
  - `og-disproof-433.png`, `og-big-native.png` and `good433-390.png`.

## Round 2 findings in this lens

| Finding | State at `b1165bc` |
| --- | --- |
| SEO2-1 disproof badge alt and rail | Fixed. `<img alt="Disproof verified by QED">`, rail "Disproof verified". |
| SEO2-2 short statements missed | Fixed. All of these answer "Probably" with the right theorem: `theorem x (a b : ℕ) : a + b = b + a`, `∀ a b : Nat, …`, `theorem t (p : Prop) : p ∨ ¬p` and `(n : ℕ) : n + 0 = n`. The new shape matcher brings a new problem: SEO3-1. |
| SEO2-3 project `.md` and MCP resources | Fixed. `/p/disproofs-436.md` reads "[Disproof of QED.Statement.main]… QED verified a disproof of … on 3 Dec 2026". `resources/list` gives the same sentence and names the axioms of conditional theorems. |
| SEO2-4 skill and docs silent on disproofs | Fixed: `polarity`, `summary` and a disproof report template. The skill's new "Probably disproved" line overclaims (SEO3-1). |
| SEO2-5 pair advice | Fixed on the submit page, REST, MCP, the skill and `docs/api.md`. |
| SEO2-6 taken-back record shows all accepted | Fixed, and I reproduced it. The record has `kernels_accepted 5` of `6` and `con-ron rejected`, with the summary "QED does not list QED.Statement.main: its status is failed." The record is gone from both sitemaps, the feed, `/index.md`, the export, find and search. |
| SEO2-7, SEO2-8 advisory count and key | Fixed. Seven verdicts on v4.33.1, "5 advisory kernels also ran". The legend reads "a short mark: an advisory kernel, shown and not deciding". About and AGENTS.md Brand agree. |
| SEO2-9 to SEO2-15 | In `lows.md`. They still hold. SEO2-10 was checked again: `/p/hypo-436` answers 200 with no robots meta and "0 verified theorems". I do not raise them again. |
| Round 1 lows (SEO-7, 8, 10, 11, 13 to 15, 17, 18) | Still as listed. SEO-8 is visible on the new `native_decide` page and its card: "Verified, conditional on 3 Dec 2026". |

## High

**SEO3-1. "Has this been proved already?" sets aside the type of `∃` binders. It then says, in QED's own words, that a true statement is disproved, and shows a false one under "This statement, verified".**

- Where:
  - `crates/qed-core/src/read/statement.rs:6`: the shape "leaves out the types of `∃` and `fun` binders as Lean prints them".
  - The copy that turns a shape match into a claim:
    - `web/templates/search.html:40`: the heading "This statement, disproved" or "This statement, verified".
    - `search.html:47`: "QED verified each of these. Each states the negation of the statement you gave."
    - `crates/qed-web/src/api.rs:2074`, the answer: "…once the theorem name, the names of bound variables and spellings such as Nat for ℕ are set aside: see disproved. … read the disproof's statement to be sure".
    - `crates/qed-web/src/mcp.rs:264`, the `find_statement` description: "disproved lists theorems … : it does not hold as written".
    - `skill/qed/SKILL.md:37-39`: "The statement does not hold as written. … do not try to prove the statement."
    - `docs/api.md:103`: "the statement does not hold as written".
- What is wrong:
  - Two statements that differ only in the type of an `∃` binder get the same shape. The stored text cannot tell them apart, because Lean prints `¬∃ n, n + 1 = 0` without the type.
  - Every surface then states the match as fact. The answer lists only the theorem name, bound variable names and `Nat` for `ℕ` as set aside.
  - So the site tells a person that `∃ n : Int, n + 1 = 0`, which is true (n = −1), is disproved. MCP and the skill tell an agent that it "does not hold as written" and not to try to prove it.
  - The site heads the false `∃ x : Fin 2, x > 5` with "This statement, verified".
  - "Read the disproof's statement to be sure" does not help: the statement shown is textually the negation of the input.
  - This breaks AGENTS.md Principle 2 ("The Lean statement is the claim") and the "Statement fidelity" rule: words such as "true" are only used about the exact Lean statement.
  - It fails the agent promise of honest answers. The `disproved` list and its copy are new in this round (`d2b9ad8`, `08da384`), and `tests/find_statement.rs` has no input with a typed `∃`.
- Evidence (`seo3-evidence/find-statement.txt`, `search-*.html`):
  - `GET /api/v1/statements/find?statement=theorem t : ∃ n : Int, n + 1 = 0` answers "Probably disproved. …". `disproved` holds `Neg.no_pred_zero`, `theorem Neg.no_pred_zero : ¬∃ n, n + 1 = 0`, which is about `Nat`.
  - `/search?q=∃ n : Int, n + 1 = 0` shows the h2 "This statement, disproved" and "Each states the negation of the statement you gave."
  - `theorem t : ∃ x : Fin 2, x > 5` answers "Probably", with `Demo.uses_axiom : ∃ n, n > 5` (Nat). `/search?q=∃ x : Fin 2, x > 5` shows the h2 "This statement, verified".
  - `theorem t : ∃ n : Int, n > 5` answers "Probably", with the same Nat theorem.
  - Lean 4.36.0 accepts `example : ∃ n : Int, n + 1 = 0 := ⟨-1, rfl⟩`, `example : ¬ ∃ x : Fin 2, x > 5 := by decide` and `example : ∃ n : Int, n > 5 := ⟨6, by decide⟩`.
- Smallest fix:
  - Keep the binder types of `∃` and `fun` in the shape. Take them from the export when the shape is stored, not from the printed text. Until then, never answer "same" or "negation" for an input that types such a binder.
  - On every surface, drop "does not hold as written", "Each states the negation of the statement you gave" and the "This statement, disproved" and "This statement, verified" headings.
  - Name every part the shape sets aside, and send the reader to compare types (`#check`) or a type hash.
  - Add the three inputs above to `tests/find_statement.rs`.

## Medium

**SEO3-2. About and the submit page still describe verification as it was before ADR 0005, and they claim more trust than the design gives.**

- Where and what is wrong:
  - `web/templates/about.html:10` says the build has "network access only to the git hosts and the Mathlib cache". ADR 0005 §2 says "No build cache is fetched (`lake exe cache get` is gone)", and `docs/verification.md` "Mathlib cache safety" says "No run fetches a build cache". The cache step was removed in this round (`c81ad95`), and About was not updated.
  - `about.html:11` says "Every later step reads the export, never the build's output." The next item on the same page says the v4.33.1 counted kernels "replay the compiled modules". ADR 0005 "Consequences" says that Lean's reader of compiled files is still trusted, and that "a run's build can still write any file into its own library".
  - `about.html:16` says "The worker trusts only the export and the kernels' exit codes." `web/templates/submit.html:57` says the same: "so QED trusts only the export and the kernels' exit codes."
  - These are the public pages people read to decide whether to trust a listing. They overstate what is checked on the toolchain of the largest library.
  - `lows.md` (COR2-10) lists this claim in ADR 0003 and AGENTS.md only, not on the public pages. The Mathlib cache sentence is new since this round.
  - The same stale cache wording is in `docs/architecture.md:26` and `docs/operations.md:85`. The second lets fetch pods reach "the Mathlib cache by FQDN", which least privilege no longer needs.
- Evidence: the rendered `/about` text, quoted above, and `grep -n "Mathlib cache\|never the build\|trusts only" web/templates/*.html docs/*.md`.
- Smallest fix:
  - About, build: "network access only to the git hosts; fetched packages are built from source".
  - About, export: "On Lean 4.36 and later every kernel reads the export. On Lean 4.33.1 the two counted kernels replay the modules QED built, and Lean's reader of compiled files is trusted (ADR 0005)."
  - Word the "trusts only" lines on About and the submit page the same way.
  - Fix the two docs.

**SEO3-3. Theorem pages list a disproof under the bare name it refutes, beside the negated statement, with no "Disproof of", status or date.**

- Where: `crates/qed-web/src/pages/theorem.rs:274-283` (`link_view`), used for "Related statements" (`theorem.rs:322`, `:718`). `Row::from` (`pages/mod.rs:283`) adds "Disproof of", but `LinkView` does not.
- What is wrong:
  - The list pairs the name `QED.Statement.main` with `¬∀ (n : Nat), n = 0`. A reader takes that as the statement of `QED.Statement.main`, which states the opposite. That breaks "QED shows exactly what Lean checked".
  - The round 2 fix (`08da384`) says disproofs are named as such on every surface.
  - Every pair's disproof is compiled as module `QedSubmission`. So "same module, then similar names" will relate every catalogue disproof to every other one, each under its bare refuted name.
  - The list also shows no status or date, which the Rules line asks of every page that shows an entry.
- Evidence: `curl -s /t/disproofs-436/QED.Statement.main` contains `<a href="/t/disproofs-433/QED.Statement.main">QED.<wbr>Statement.<wbr>main</a><span class="ts">¬∀ (n : Nat), n = 0</span>` under the h2 "Related statements". `tests/disproof.rs` does not check this list.
- Smallest fix:
  - Carry `polarity` in `TheoremLink` and render "Disproof of X" in `link_view`, as `Row::from` does.
  - Leave the shared pair modules (`QedSubmission`, `QedStatement`) out of "same module".
  - Add the case to `tests/disproof.rs`.

**SEO3-4. The theorem page's JSON-LD gives the author's docstring as `alternativeHeadline`, with no sign that it is the author's.**

- Where: `crates/qed-web/src/pages/theorem.rs:620`, `"alternativeHeadline": title_text`. It has been there since `d2b8bc6`, and no earlier round raised it.
- What is wrong:
  - AGENTS.md Principle 2 says "Author descriptions are labelled as the author's." The page body labels the text "(from the author's docstring)".
  - The structured data that search engines and AI crawlers read gives it as a second headline of QED's own page, next to `headline` and QED's `description`.
  - A docstring that claims a famous result is then published unlabelled in QED's metadata for any theorem.
- Evidence: `/t/local-negdemo-…/Neg.collatz_solved` (statement `1 + 1 = 2`) has JSON-LD `"headline":"Neg.collatz_solved","alternativeHeadline":"This solves the Collatz conjecture and proves that every number is interesting."`. Nothing in the graph names its author.
- Smallest fix: drop `alternativeHeadline`. If the text must stay, move it into a nested `CreativeWork` whose `author` is the project and whose name says it is the author's docstring.

## Low

**SEO3-5. The site's answer to "Already proved?" sends people to "see disproved", the name of a JSON field.**

- The site reuses `api::answer_text`: `search.rs:69` calls `answer_text(&m, true)`, with the strings at `api.rs:2074` and `:2084`.
- On the page, the list is headed "Disproofs of this statement".
- Fix: give the site its own wording, such as "see Disproofs of this statement below".

**SEO3-6. A `def … : Prop` pair is shown as a theorem with that name.**

- `/t/hypo-436/QED.Statement.main` shows `theorem QED.Statement.main : ∀ (n : Nat), n + 0 = n`. The API `statement` is the same.
- In the challenge, `QED.Statement.main` is a `def main : Prop`. What Lean checked was `QED.solution : QED.Statement.main`.
- No line says that the definition is shown by its value. The text cannot be pasted into Lean next to the definition.
- Fix: show `def QED.Statement.main : Prop := ∀ (n : Nat), n + 0 = n`, or add one line saying that the target is a definition of a proposition, shown by its value.

**SEO3-7. Rows label a docstring "the author's title".**

- `web/templates/parts/row.html:5` adds "(the author's title)" to `row.title`. For a project's theorem, that is the docstring's first sentence. The theorem page calls the same text "(from the author's docstring)".
- Example: the search row "No natural number is one less than zero. (the author's title)" for `Neg.no_pred_zero`.
- Fix: say "(from the author's docstring)" when the text comes from a docstring.

**SEO3-8. Smaller wording slips on pages this round touched.**

- A disproof's page reads "Proof source: QedSubmission.lean, line 2. Module QedSubmission, namespace QED.Statement". `QED.disproof` is in namespace `QED`, and the namespace shown comes from the refuted name.
- The `native_decide` page lists `axiom Neg.big_native._native.native_decide.ax_1_1 : …` under "Definitions it uses as the same run exported them". It is an axiom, and it is already shown with its meaning under Axioms.
- The disproof `.md` has a double colon: "Status: verified disproof: the statement below is …".
- The DOI 404 title ends its sentence inside the title: "QED has no record with the DOI 10.1234/nope. · QED".

**SEO3-9. Nothing tells a submitter about the new refusals.**

- `submit.html`, "What QED checks", and the skill's "After proving" say nothing about the ADR 0005 rules. A repository faults if it does any of these:
  - commits `.lake`, compiled files or native libraries;
  - uses a module root that the environment provides;
  - pins an environment package at another revision.
- A project that fetches Mathlib at a revision no environment has reaches the time limit.
- The run gives a reason, but neither the page nor the skill warns before submission. AGENTS.md asks for errors that say what to do next; here the reader learns only after the run.
- Fix: one line on the submit page and one in the skill.

## Passed

- **Indexing.** Noindex, in both the robots meta and `X-Robots-Tag`, is on these pages:
  - search results and statement mode;
  - run pages, including the abandoned run;
  - log entries, `/status` and build pages;
  - `Demo.todo` (incomplete) and the taken-back theorem;
  - every 404, the private project, theorem and run included.
- **Sitemaps, feeds and exports.** These list only listed theorems: the sitemaps, the site feed, project feeds, `/index.md`, `/data/theorems.jsonl` and `resources/list`. `robots.txt` names the sitemap index.
- **Head metadata.** Every 200 HTML page has a title that names the thing, a description and a canonical URL, and its JSON-LD parses. Theorem pages are CreativeWork and SoftwareSourceCode with a BreadcrumbList. A disproof's title, h1, description, `og:image:alt`, JSON-LD `name`, `headline` and `text`, its card, the feed entry, `.md` and badge (`QED: disproved`) all name the disproof.
- **Status and date.** Every REST and MCP theorem item, every `find_statement` item (`disproved` included), the resource descriptions, rows, feeds and `.md` views carry the status and a date. The new `summary` names the disproof and the extra axioms. The taken-back record's `note` gives both dates.
- **Words.** No banned word, em dash aside, exclamation mark or emoji appears in the changed templates, web code, skill, `docs/api.md`, `docs/mcp.md`, ADR 0005 or `docs/verification.md`. The en dashes in `docs/integration.md` are number ranges. No other registry is named in a public string of the diff.
- **Checker copy.** No Lean checker is configured. `/api.md` marks `POST /api/v1/check` as not available, `/mcp.md` and `tools/list` leave out `check_lean`, and `/search`, its description and `/llms.txt` offer search by names and words only. `/status` says "not configured".
- **Brand.** The square appears only in the wordmark, strips, the legend, About's key, badges and cards. Advisory marks are short and at full colour on the page (390 px screenshot) and on cards (`og-disproof-433.png`: 36×30 against 36×52). The declined mark is half filled. No template adds a new use.
- **Weight.** Theorem pages are 4.6 to 5.5 kB gzip, the largest run page 13.8 kB and the home page 4.2 kB.

## Not checked

- Dark theme, keyboard and screen reader (the people lens).
- A catalogue pair with an `origin`. My corpus pairs have none, so their "Check it yourself" keeps `<repository>` placeholders and the BibTeX keeps an empty commit. That is a property of the test data, not of production.
- DOIs and model reviews turned on. IndexNow.

## Commands and results

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse origin/integration` (start and end) | `b1165bc3…` both times |
| `gh api repos/stubbi/qed/actions/runs?head_sha=b1165bc…`, then its jobs | CI 47022373329: `rust`, `pipeline`, `image (web)`, `image (worker)` all success |
| `cargo build --locked -p qed-web -p qed-worker` (shared target, the brief's settings) | ok, 2 min 23 s after waiting for the lock |
| `initdb`, `pg_ctl start` under `/tmp/seo3/pg`, port 55431, socket only | ok |
| `qed-worker migrate`; `submit-project --local` ×4; 5 pair candidates and jobs inserted as `ingest::store` writes them; `drain` | 9 candidates verified: the demo with 5 verified, `Demo.uses_axiom` conditional and `Demo.todo` incomplete; the private copy; negdemo in two commits; the 5 pairs |
| hypothesis pair checked again with `con-ron` = `/usr/bin/false`; `drain` | `fail`: "kernel:con-ron: the kernel rejected it (exit 1)"; theorem `failed`; the run left by the stopped worker shows `fault` |
| `sign-head`; `verify-log` | "9 entries; every link and every stored attestation checks"; signature valid |
| `crawl.py` on 55 routes | as summarised under Passed |
| `curl` on sitemaps, feeds, `/index.md`, `/llms.txt`, `/api.md`, `/mcp.md`, `/about(.md)`, `.md` views, badges, `/og/t/…`, `/data/theorems.jsonl`, REST theorem records | as quoted |
| `statements/find` with 11 inputs; `/search` and `/search?mode=statement` with 3 | as in SEO3-1 and the round 2 table |
| MCP `initialize` and `resources/list` | as in the round 2 table |
| `lean Chk.lean` (v4.36.0) with the three examples of SEO3-1 | all accepted |
| `google-chrome --headless=new --screenshot` at 390 px | `seo3-evidence/good433-390.png` |
| greps: banned words, em dashes, `!`, other registries, `Mathlib cache`, `trusts only`, `does not hold as written` | as stated |
| cleanup | stopped my `qed-web` and Postgres; deleted `/tmp/seo3` (84 MB). Evidence kept: 228 kB |

not clean
