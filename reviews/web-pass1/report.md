# Review pass 1 of `web` (6e94a80): experience for people and agents

Reviewer: fresh agent ad364ce, 2 Dec 2026. Verdict: not clean (5 High, 15 Medium, 14 Low).
Screenshots: shots/<page>_<width>_<theme>.png (81). Check data: checks-*.json. Scripts: tools/.
Method: own server on a freshly seeded database (402 theorems, fixtures, fake PISA); 43 routes at
390 px (touch) and 1280 px, light and dark; axe-core; keyboard; accessibility trees; Slow 3G with
4x CPU; curl against /api/v1 and JSON-RPC against /mcp.

Passed: no page scrolls sideways at 390, 1280 or 320 px; axe found only `region` (dev band) and
`empty-table-header` (UX-17); focus visible everywhere, skip link first, no traps; pages complete
without JavaScript; first content at about 5 s on Slow 3G (HTML 5.7 to 6.9 kB, CSS 6.9 kB, fonts
141.6 kB of 156 kB).

## High

UX-1. Exact Lean name search misses the theorem once more than 2,000 rows share its words
(site, REST, MCP). crates/qed-core/src/read/search.rs:153-190 takes `limit 2000` unordered rows
before scoring; the exact-name bonus only applies inside them. Reproduced with 2,500 rows sharing
the words of Nat.Prime.two_le: not on any of 20 pages. Fix: look up the exact name and up to 50
name-prefix matches (web_theorems_name_c) before the cap, rank them first, redirect to a single
exact hit.

UX-2. "Newest" means "last run", so re-verification buries new results; no "since" filter.
read/theorems.rs:101 sorts by last_verified_at; list items carry only verified_at (api.rs:343);
unknown `since=` is ignored (200 with all rows). Fix: first_verified_at on items;
first_verified_after and verified_after filters in API and MCP; home, fields and feeds by first
verification (or "New" and "Re-verified" apart); reject unknown parameters.

AX-1. "Has this been proved already?" says "not verified" for the same theorem written
differently. api.rs:1049-1132 and read/search.rs:355-420 compare text only; never elaborated,
never type-hashed. Examples that should match Nat.exists_infinite_primes: `theorem foo (m : ℕ) :
∃ q, m ≤ q ∧ Nat.Prime q`; `theorem t (n : Nat) : ∃ p, n ≤ p ∧ Nat.Prime p`; `∀ n : ℕ, ∃ p, n ≤
p ∧ Nat.Prime p`. Similar items carry no score; nonsense input gets 8 "closest" results;
search.html:16 promises "the same type first". Fix: elaborate and compare type hashes; until then
say "No text match. QED compared text only, so this does not mean it is unproved."; score similar
items; say when input does not parse.

AX-2. Over MCP an agent can submit but cannot follow the submission. submit_repository points to
HTTP URLs only. No MCP tool for submissions, projects, fields, step logs, log entries or a pair's
files. Fix: get_submission (state, queue position, run ids, listed theorems, poll hint), a project
listing with the UX-2 date filters, get_step_log.

UX-3. A pair theorem's statement uses definitions no page shows. /t/open-math-agents/
OMA.S_oeis_a003435.main never says what `a` is; uses: [], file: null, source_url: null;
/api/v1/verifications/{id}/files/Challenge.lean is 404 for pairs read from a repository.
Definitions never get pages, so Nat.Prime links nowhere. Fix: "Definitions this statement uses"
with each project-local constant's Lean source at the verified commit; for pairs, link the
statement and proof files.

## Medium

UX-4. Conditional theorem page contradicts itself: theorem.html:48 says every kernel accepted
under "4 of 6 kernels accepted"; about.html:12 says a kernel that cannot run is a fault; declined
and crashed share one mark; no date in the conditional header (theorem.html:13-14). Fix: a
"declined" verdict, status-dependent sentence, date in header.

UX-5. Citation and badge drop "conditional" (theorem.rs:362-380, 388-391). Fix: "Verified by QED,
conditional on <axiom>" in both citations; badge alt text from status.

UX-6. Lists show author titles unlabelled next to "Verified" (parts/row.html:4-6); a conjecture
title sits on a theorem that proves its negation. Fix: label as the author's.

UX-7. Project page "Go to name", filters and pager leave results off screen (project.html:20, 69).
Fix: #theorems fragment, or fold the namespace and module lists when filtered.

UX-8. Project empty states say false things (project.html:60, browse.rs:263); unknown ns/module
answers 200 and is indexable. Fix: describe the filter with a "show all" link; 404 with
suggestions for unknown namespace or module.

UX-9. Following a running run: site.js:84-94 updates only square colours; no live region; reload
on finish loses state; without JS a timed 10 s refresh (run.rs:381, layout.html:10; WCAG F41,
2.2.1 level A); submission page does not update. Fix: role=status line per step change, update in
place, a Reload link instead of timed refresh, link the running run from the submission.

UX-10. Every log line number is a tab stop (render.rs:175). Fix: tabindex="-1".

UX-11. Search-as-you-type re-announces the whole results region (search.html:53). Fix: announce a
short count only.

UX-12. "Email for the result" is collected but nothing sends email (submit.html:33, 56; MCP
`contact`). Fix: remove until email exists.

AX-3. API and MCP docs omit the statement lookup (/api, /api.md, /mcp table of 8, /mcp.md,
/llms.txt), the pair files and single log entry endpoints. Fix: add them; lead llms.txt with
"Has this been proved already?".

AX-4. search_theorems ignores project, field and status for "similar in meaning" items and
reports total: 0 with them (mcp.rs:224-238, search.rs:261); unknown project returns items; REST
returns none. Fix: filter them or return a separate labelled list.

AX-5. Unknown values accepted silently (?project=Mathlib wrong case; since=; get_theorem with
project "Mathlib"). Fix: 400 with "Did you mean mathlib?", reject unknown parameters, match
project ids case-insensitively.

AX-6. MCP errors point agents to REST and suggest nothing (api.rs:417, mcp.rs:208). Fix: name the
MCP tool to call next; up to 3 nearby names.

AX-7. Same field, different meanings across tools: `statement` (signature with stray ": " or
".{v}" vs full declaration), `verification` (string vs object), uses_listed/used_by without
project, no outputSchema. Fix: one item shape everywhere, project plus name in every reference,
outputSchema per tool.

AX-8. A failed theorem's record says QED checked it (api.rs:438); not-found hint says only
verified theorems have records. Fix: status-dependent note.

UX-13. Published log check stops at entry 1,000 (pages/log.rs:97) and runs 4 jq per entry. Fix:
one jq pass over /data/log.jsonl, or loop on next_after.

## Low (collect in one follow-up unless a one-line fix in a file already changed)

UX-14 unlisted theorem h1 at 13.76 px (theorem_unlisted.html:5, site.css:64). UX-15 brand square
used beside "Failed"/"Did not pass" (run.html:8, submission.html:7) and before the statement
answer (search.html:41). UX-16 "20 more constants" with none shown (theorem.html:110). UX-17 five
buttons named "Copy"; breadcrumb separators read; step status read twice (run.html:37-39); search
results without heading; submit hints not tied to fields, focus not moved to error summary; legend
aria-label ignored; empty table header in runs table. UX-18 theorem 404 links to empty /search and
suggests no nearby names. UX-19 code breaks inside words in narrow columns at 1280 (/mcp, /data).
UX-20 outlined "not run" square 2.85:1 in light theme. UX-21 "Run a witness" linked but last step
answers 503. UX-22 pair run page has no real reproduce command (run.rs:446-450). UX-23 theorem
pages do not link to module or namespace (theorem.html:97). UX-24 "Used by" stops at 50; only 10
builds; no top-level namespace entry. UX-25 leading ": " or ".{u}" in API, MCP resources, feeds,
preview images; raw ISO times; raw LaTeX in titles. UX-26 logs do not wrap at 390 px. UX-27 empty
/search shows only the form. AX-9 find_statement limit does not cap similar or exact items; MCP
responses lack rate-limit headers. AX-10 submission JSON `listed` includes failed theorems.

## Agent tasks done for real

| Task | Calls | Size | Problem |
| --- | --- | --- | --- |
| Already proved? | find_statement | 15.7 kB at limit 3 | AX-1 |
| Statement, axioms, dependencies, evidence | search_theorems, get_theorem, get_verification | 7.5 + 9.4 + 30.7 kB | UX-1, AX-7 |
| What project P proved since D | REST 73 kB per 100, or MCP search with empty query | | UX-2 |
| Submit and follow | submit_repository, then REST only | 0.5 kB | AX-2, UX-9, UX-12 |

## Five changes for best in class

1. "Already proved?" by elaborated type hash, scored near matches, parse errors reported.
2. Name search that works at any scale; module and namespace breadcrumbs on every theorem.
3. "New" apart from "re-verified": first_verified_at, date filters, a "New" view, per-release changelog.
4. MCP at parity with the site: submissions, project listing, step logs, definitions; one item shape with outputSchema; errors naming the next MCP tool.
5. The whole claim on the theorem page: definitions inline, extra axioms explained in plain words, "declined" apart from "no verdict", conditional carried into citation and badge.
