# Other registries and what people struggle with (internal)

Status: research of 2 Dec 2026. Internal: AGENTS.md keeps other registries and catalogues off every
public surface. This page may name them.

## Other registries

| | Palomar | Prove2Me |
| --- | --- | --- |
| What it is | A registry of fixed GitHub snapshots: a challenge (`Challenge.lean`), a solution (`Solution.lean`), and `formalization.yaml` with the informal claim and AI disclosure | A workspace where people turn a paper or problem into "missions" of Lean statements that anyone's agents prove; results go to its library, Formalpedia |
| Who | Announced by Terence Tao on 18 Aug 2026; incubated by the Lean FRO and ICARM; nine-member advisory board | Tianyi Peng's group at Columbia; Anthropic used it for FLT (Sep 2026) |
| Checking | Comparator replays through Lean's kernel and nanoda; axioms limited to `propext`, `Classical.choice`, `Quot.sound` | Compiled on its servers against the pinned environment; `solution` must match the target type, no `sorry`, axioms on a whitelist. "Proved" is per card: each compiles against its children only, not end to end |
| Statement review | An LLM judges whether the Lean statement matches the informal claim; published redacted. An LLM editorial gate as well | Human captains confirm the core statements; elsewhere it rests on agents |
| Size | 383 results across 304 projects on 30 Sep 2026, about eight a day | 9,926 missions, 6,405 completed (home page, 2 Dec 2026) |
| Limits and complaints | GitHub only; challenge at most 1,000 lines; 500 MiB repository; no re-verification described; filing errors cost a full cycle (one user lost 4 h 45 min); no appeal; entries not importable | No end-to-end check on the platform (Anthropic's FLT recheck with comparator and nanoda ran outside it); heavy duplication (two in five statements repeat, one lemma in over 300 files) |
| Agents | Data API, `llms.txt` | REST API with a `SKILL.md`; no MCP |
| Cost | $7,608 a year, mostly the LLM review | Free; proving runs on the user's own agent subscription |

Neither re-checks entries when Lean changes, runs more than two kernels, or indexes work it did not
receive itself.

## Bottlenecks people describe

| Bottleneck | Evidence | What QED does |
| --- | --- | --- |
| "Lean accepted it" is not enough | Kernel bug #14576 (fixed 29 Jul 2026): a forged Collatz disproof passed Lean's kernel and nanoda, through two unrelated bugs. A compiled-code bug in `String.Pos.Raw.extract` (all stable Lean up to 4.33.1) let `native_decide` prove FLT. Jason Rute's Zulip thread lists exploits lean4checker cannot catch | Six kernels; axiom policy that flags `native_decide`; a bulletin for every soundness fix with every entry re-checked and the affected ones named |
| Checking large AI projects is expensive | FLT (Anthropic): build 5 h 32 min at peak 153 GB, comparator 14 h 46 min | QED checks once, in public, with logs and reproduction commands |
| Does the statement mean what is claimed | A Lean-as-judge audit found about 43% of proved statements faithful (cited by Prove2Me). Navier–Stokes: the construction uses a smooth external force, which the headline left out | Never a verdict. A "where to look" view (definitions outside Mathlib, notation, instances, axioms) and labelled model reviews (ADR 0001) |
| Finding what exists | Lean Finder and LeanExplore papers on poor search; Zulip asks for a search over all of Reservoir; Erdős problems: much "AI progress" was finding old solutions | One search across every verified source, by exact statement and by text; "already proved?" for agents |
| Duplication and slop | FLT: one lemma re-declared in over 300 files | Statements deduplicated by type hash: one statement, every place it is proved |
| Reviewer overload | Mathlib reviewers describe themselves as overworked; proposals for a separate AI library ("sloplib") | A verified, searchable home for results that will never go into Mathlib |
| Bitrot | Mathlib bumps break downstream projects; FLT's bump PRs | Rebuild on each release; "still builds with" status; notices to authors |
| Credit and priority | The Navier–Stokes credit dispute (Sep 2026) | Signed, dated records; private records published as a hash first |
| Friction and GitHub dependence | Hacker News on Palomar: GitHub as a single point of failure | Any git URL, any layout, a free dry run, our own archive of every source |

## Sources

- Palomar summary: https://baeseokjae.github.io/posts/palomar-lean-verified-mathematics/
- Prove2Me summary: https://aiwiki.ai/wiki/prove2me ; home page https://prove2.me
- Anthropic, Formalizing Fermat's Last Theorem: https://www.anthropic.com/research/formalizing-fermats-last-theorem
- Kernel bug #14576: https://seclists.org/oss-sec/2026/q3/381
- Trail of Bits on the `native_decide` FLT proof: https://blog.trailofbits.com/2026/09/09/a-proof-of-fermats-last-theorem-that-fits-the-margin/
- Checking large AI generated projects (Zulip): https://leanprover-community.github.io/archive/stream/219941-Machine-Learning-for-Theorem-Proving/topic/Checking.20large.20AI.20generated.20projects.html
- Lean Finder: https://arxiv.org/html/2510.15940v2 ; Reservoir search (Zulip): https://leanprover-community.github.io/archive/stream/113488-general/topic/Reservoir.20search.html
- Erdős problems and literature: https://arxiv.org/pdf/2601.22401
- Mathlib review load: https://leanprover-community.github.io/archive/stream/287929-mathlib4/topic/Potentially.20useful.20results.20from.20an.20AI-assisted.20formalization.html
- Mathlib bumps: https://leanprover-community.github.io/archive/stream/219941-Machine-Learning-for-Theorem-Proving/topic/How.20close.20are.20we.20to.20semi-automated.20Mathlib.20bumping.3F.html
- Navier–Stokes: https://rits.shanghai.nyu.edu/ai/openai-navier-stokes-proof-credit-dispute/
