# Ingest plan: Tao's app, Prove2Me, Left to Solve, OpenAI and Anthropic

Status: research of 3 Dec 2026, read only. Nothing was ingested, submitted, pushed or opened.
Internal document: other registries are named here as context (AGENTS.md, "Rules").

The owner asked: "once live, fill it with as many proofs as you can find on Terence Tao's app,
prove2me and lefttosolve as well as the GitHub repos of OpenAI and Anthropic."

QED lists only what it verified itself (AGENTS.md, principle 1). Every count below is what a source
offers or claims. A source's labels ("misstated", "claimed", "Proved", "trust: high") are the
source's and stay labelled as such. "Not confirmed" marks what I could not check.

## Summary

- "Terence Tao's app" is most likely **Palomar** (palomar-registry.org), which Tao announced and
  helps run. Second reading: Tao's Erdős problem database. Confidence about 70 % and 20 %.
- Palomar now has a public CC0 JSON API: 1,826 results, 1,382 projects, 11,614 compared theorem
  names, on 23 toolchains and 94 toolchain and Mathlib combinations.
- **Prove2Me** (prove2.me, Columbia) lists 926,714 theorems, 862,408 of them machine checked. Its
  proofs are reachable only through an authenticated API that robots.txt disallows, and its older
  contributions have no stated licence. Blocked until the operators agree.
- **Left to Solve** has 36,820 proof files and a feed of 32,674 accepted results. All of it runs in
  the one Mathlib environment QED has today (v4.33.1, Mathlib `0df444a3`).
- **OpenAI**: three Lean 4 repositories (`math`, `ten-proofs`, `NavierStokesAndEuler`), 440 compared
  theorem configurations in all, on three toolchains QED does not have yet.
- **Anthropic**: `formal-math` (6 projects, 555 compared theorem names, 82,304 source declarations),
  `fermats-last-theorem` (XL: 153 GB build peak, 230 GB comparator peak) and `FlashProve`.
- Day one can verify Left to Solve, 22 Palomar entries and three Anthropic projects in the existing
  environments: about 254 to 1,167 node-hours, EUR 41 to 189, 2.7 to 12 days on 4 cpx52 nodes.
- The following queue needs 10 new environments (up to 20 more for Palomar's tail), the code
  changes G3 to G6 and one XL machine: about 1,106 to 1,316 node-hours (EUR 179 to 213) plus about EUR 472
  for Anthropic's FLT.

## How this was measured

| What | How |
| --- | --- |
| GitHub | `gh api` refuses every path in this session ("sessions are bound to their configured repositories", HTTP 403), so the trees API was not available. Instead: `git ls-remote`; tree-only clones `git clone --filter=blob:none --no-checkout --depth 1` (largest download 34 MB); a sparse checkout of six small Anthropic projects (65 MB for `lattices`); single files from `raw.githubusercontent.com` at pinned commits. No clone over 100 MB. |
| Repository listings | The Reservoir index `leanprover/reservoir-index` at `45b33a8b` (1 Dec 2026) lists `openai/navierstokesandeuler` and `anthropics/flt_e2e` only. The page `github.com/orgs/anthropics/repositories?language=lean` (WebFetch) lists 3 repositories. The same page for OpenAI could not be read (rate limited three times, then refused by robots.txt). Web searches and `git ls-remote` probes found the rest. |
| Declarations | Same regex as `docs/sources.md` (theorem and lemma lines, comments stripped), script `count_decls.py` in scratch. Source counts, not export counts. |
| Palomar | Every page of `GET https://data.palomar-registry.org/api/v1/results` (74 pages, revision 1717), all 1,826 entry records under `/entries/`, and a random sample of 300 `mechanical-report.json` files (seed 20261203) for time and memory. |
| Left to Solve | `GET https://lefttosolve.com/api/solved` (13.7 MB, 3 Dec 2026 02:18 UTC) and the repository tree at `5fc19e6d` (3 Dec 2026 02:21 UTC). |
| Prices | Hetzner pages fetched 3 Dec 2026, excluding VAT. |

## Cost model

| Item | Value | Source |
| --- | --- | --- |
| cpx52 | 12 vCPU (AMD), 24 GB, 480 GB NVMe | [Hetzner CPX plans](https://www.hetzner.com/cloud/regular-performance/) |
| cpx52 price | "from EUR 0.1370 per hour"; monthly cap EUR 100.99 in NBG1, EUR 85.49 in HEL1 | same page |
| cpx52 in NBG1 per hour | EUR 0.162, derived: 0.1370 × (0.1748 / 0.1479), the ratio of nbg1 to hel1 hourly prices observed 2 Dec 2026 by [Spare Cores](https://sparecores.com/server/hcloud/cpx52). The cluster runs in NBG1 (`infra/main.tf` in stubbi/cloud: `location = "nbg1"`). | derived |
| Availability | The CPX52 "Create" button read "This product is currently unavailable" on 3 Dec 2026 | Hetzner page above |
| Node capacity used here | 8.4 CPU-hours per node-hour (12 vCPU at 70 % use); about 22 GB for pods (not confirmed) | assumption |
| Pool | at most 4 nodes (`lean_max_nodes = 4`, `lean_server_type = "cpx52"` in stubbi/cloud `infra/variables.tf`) | stubbi/cloud |
| Largest cloud server | CCX63: 48 vCPU, 192 GB, from EUR 1.1626 per hour | [Hetzner CCX](https://www.hetzner.com/cloud/general-purpose/) |
| XL machine | AX162: AMD EPYC 9454P (48 cores), 128 to 512 GB DDR5 ECC, EUR 614.00 per month or EUR 0.9840 per hour, EUR 304.00 setup, FSN1 and HEL1 only | [Hetzner AX162](https://www.hetzner.com/dedicated-rootserver/ax162/) |
| RAM for the AX162 | EUR 119.00 per month per 64 GB DDR5 ECC step (which line applies to the AX162: not confirmed) | [Hetzner add-on prices](https://docs.hetzner.com/robot/dedicated-server/dedicated-server-hardware/price-server-addons/) |

Per-entry estimates:

- **A Mathlib pair** (Left to Solve). Measured by QED: build 11 s, export 5 s, proof build 66 s
  (4.4 GB peak), export 65 s, `leanchecker` 103 s, lean4lean 94 s; "2 minutes in total" with a warm
  page cache (`docs/engine-status.md`, "A Mathlib pair"). Each pair is 27 Kubernetes Jobs
  (`docs/verification.md`, "Cost"). Range used: 2 minutes and 5 pairs per node (150 pairs per
  node-hour) to 7.5 minutes and 4 pairs per node (32 per node-hour).
- **A Palomar-style project.** Palomar's own runs in the sample: mean 737 s wall and 2,711 CPU
  seconds, median 206 s and 442 CPU seconds, p99 11,952 s and 62,055 CPU seconds; peak memory
  median 8.3 GiB, p99 25.4 GiB, maximum 29.8 GiB; 3 of 300 above 24 GiB. Palomar runs one or two
  kernels and the comparator. QED runs two counted kernels by module replay before v4.36 and six
  after, so I use twice Palomar's mean: 1.5 CPU-hours per entry.
- **A project without Palomar data.** Build CPU scaled by lines from `anthropics/formal-math`'s
  `eth/` (152,420 lines; README: "about 8 minutes on 24 virtual CPUs", "about 7 GB"), so about 2.1
  CPU-hours per 100,000 lines, and three times that with QED's kernels. Large libraries use
  Anthropic FLT's density instead: 5 h 32 min at 96 jobs for 60,478 files, at most 8.8 CPU-hours per
  1,000 files.
- **A new environment.** Image (Mathlib cache, `lake build --no-build`) plus environment replay:
  3 to 10 node-hours each. Not measured: `docs/engine-status.md` estimates "about 2 CPU hours" for
  `leanchecker` over Mathlib "but expect several times that", and lean4lean needed more than 5.5 GB
  on 57 modules.

## 1. Sources

### 1.1 Which app is "Terence Tao's app"

| Candidate | Evidence | Lean proofs to ingest | Verdict |
| --- | --- | --- | --- |
| Palomar registry | Tao's post of 18 Aug 2026: "I am happy to announce that Palomar registry of Lean verified mathematics ... is now open for submissions"; he serves on its scientific advisory board ([post](https://terrytao.wordpress.com/2026/08/18/palomar-a-registry-of-lean-verified-mathematics/)). A guide lists him as one of four technical maintainers ([baeseokjae](https://baeseokjae.github.io/posts/palomar-lean-verified-mathematics/)). Its first entry is his Sendov formalization, `PALOMAR-2026-08-13-000001`. Press frames it as his announcement ([letsdatascience](https://letsdatascience.com/news/palomar-opens-registry-for-lean-verified-mathematics-ec8cddcc), [Zeli](https://zeli.app/en/story/49355968)). | 1,826 results | **Most likely (about 70 %).** A web app full of Lean proofs that people link to Tao. |
| Erdős problem database | Tao runs `teorth/erdosproblems`. The site erdosproblems.com is Thomas Bloom's: "I launched http://www.erdosproblems.com on 28th May 2023". Bloom no longer wants it to record AI proofs and points to Palomar ([guest post, 6 Oct 2026](https://terrytao.wordpress.com/2026/10/06/changes-to-the-erdos-problems-web-site/)). | 190 links to Lean solutions | Second reading (about 20 %). Leads, no proofs of its own. |
| Equational Theories Project | `teorth/equational_theories`, a project, not an app | one project | Unlikely. |
| Tao's own apps | Visualizers at `teorth.github.io/tao-web` ([post, 11 Jul 2026](https://terrytao.wordpress.com/2026/07/11/old-and-new-apps-via-modern-coding-agents/)); "Lean Grimoire", a logic game that can show "an in-progress Lean proof" and remakes his 2018 interactive textbook named "QED" ([post, 11 Nov 2026](https://terrytao.wordpress.com/2026/11/11/lean-grimoire/), `teorth.github.io/QED`) | none | Unlikely, nothing to ingest. The name clash with QED is worth knowing. |
| MathHelm | Forum for AI-generated papers, guest post on Tao's blog ([13 Nov 2026](https://terrytao.wordpress.com/2026/11/13/introducing-mathhelm-a-place-to-discuss-ai-generated-papers/)); "Our policy prohibits any organization from using forum content to train AI models" | none | Not a proof source. |

Tao's 132 posts of 2026 were listed with the WordPress API
(`public-api.wordpress.com/rest/v1.1/sites/terrytao.wordpress.com/posts/?after=2026-01-01`). No
other Tao app with Lean proofs appeared. The plan takes Palomar as "Tao's app" and adds the Erdős
database's links, which overlap with it.

### 1.2 Palomar

| Field | Finding |
| --- | --- |
| Operator | "an initiative incubated by the Lean FRO and by ICARM" (Tao's post above) |
| Licence of the data | "Palomar database metadata is dedicated to the public domain under ... CC0 1.0" ([data LICENSE](https://data.palomar-registry.org/LICENSE)). Linked source code keeps its own licence. |
| Licences of the sources | Recorded per entry (`source.license.detected_identifier`): Apache-2.0 1,499, MIT 245, CC0-1.0 33, BSD-3-Clause 30, AGPL-3.0 10, CC-BY-4.0 5, GPL-3.0 3, BSD-2-Clause 1 (all 1,826 entry records) |
| Machine access | Allowed. [llms.txt](https://palomar-registry.org/llms.txt): "Machines read JSON; they do not scrape these pages", "Use https://data.palomar-registry.org (CORS `*`, CC0)". `data.palomar-registry.org/robots.txt` has a content-signals preamble and no `Disallow` line. `palomar-registry.org/robots.txt` returns 404. |
| Access path | `GET /api/v1/results` (25 entries per page, opaque `next` cursor, filters `q`, `arxiv`, `msc`, `from`, `to`, `order`); full records at `/entries/PALOMAR-…-vN.json`; RSS at `/feed.xml`; `/browse/index.json`; evidence at `/evidence/<id>/<sha>/mechanical-report.json`. Preservation forks under `PalomarArchive`. |
| Size | `totals`: 1,826 results, 1,382 projects; 2,056 versions (`/browse/index.json`); 11,614 names in `formalization.theorem_names`; first entry 8 Aug 2026, newest 2 Dec 2026 23:44 UTC |
| Toolchains | 23. Largest: v4.35.0-rc2 601, v4.35.0-rc3 372, v4.35.0 349, v4.36.0 119, v4.33.0 97, v4.32.0 48, v4.34.0-rc1 39, v4.36.0-rc2 32. Only 12 entries use v4.33.1. |
| Mathlib | 85 revisions; 94 toolchain and Mathlib combinations ("pairs" below), counting 40 entries that use no Mathlib. The five largest pairs hold 1,367 entries: (v4.35.0-rc2, `06535612`) 583, (v4.35.0-rc3, `c55e6e78`) 293, (v4.35.0, `56a00585`) 288, (v4.36.0, `fc4f59e5`) 109, (v4.33.0, `db584cd6`) 94. |
| Layout | Every entry has a `comparator.json` and pins a 40-digit commit of a public GitHub repository. 328 entries name a subdirectory (`source.project_path`). 234 depend on packages other than Mathlib and its own dependencies. No entry permits an axiom beyond the standard three. |
| Source's labels | `trust.level`: high 1,825, qualified 1; `review.outcome` from a language-model review. Show as Palomar's, never as QED's. |
| Adapter | **Missing.** Needed: a `palomar` adapter that pages the API and makes one project candidate per entry with `git_repo::project_candidate`. QED's `ProjectSpec` has no subdirectory and no comparator configuration (`crates/qed-verify/src/spec.rs`, lines 52 to 58); `comparator_config.rs` parses the file but nothing uses it. |
| Environments | One per toolchain and Mathlib pair: up to 94. Kernel profiles exist for v4.33.1 and v4.36.0 only (`docs/verification.md`, "Kernels per toolchain"). |
| Compute | About 1.5 CPU-hours per entry (cost model): 2,740 CPU-hours, about 326 node-hours for all 1,826. About 1 % (3 of 300 sampled) peaked above 24 GiB in Palomar's run; Palomar requires hosts with at least 30,064,771,072 bytes (`verification_profile.limits.minimum_host_memory_bytes`). |

### 1.3 Erdős problem database

| Field | Finding |
| --- | --- |
| Repository | `teorth/erdosproblems` at `5b5a9d2e`, Apache-2.0 (LICENSE). Problem texts belong to erdosproblems.com: link, do not copy (`docs/sources.md`). |
| Size | `data/problems.yaml`: 1,221 problems; `formal_status.state: Lean` for 482; 190 with a `url` |
| Links | `plby/lean-proofs` 116, `CollinYuanjieRen/awards` 13, `williamjblair/lean-proofs` 10, `openai/math` 9, `linrock/math-proofs` 8, palomar-registry.org 7, `openai/ten-proofs` 3, others 1 or 2 |
| Licences of linked repos | `plby/lean-proofs`: no root licence (raw `LICENSE` returns 404 at `8822f7dd`). `CollinYuanjieRen/awards`: MIT ("Copyright (c) 2026 The Justin Sun Prize contributors", at `f4e7173d`). Others as in `docs/sources.md`. |
| Adapter | Missing: an `erdos` adapter that turns each `url` into a repository and pins a commit, then uses `git_repo::project_candidate`. Many URLs point at branches. |
| Source's labels | States such as "disproved (Lean)" and "open (Lean)" are the database's. |

### 1.4 Tao's other repositories

| Repository | Toolchain | Notes |
| --- | --- | --- |
| `teorth/equational_theories` (`02b063b6`) | v4.29.1, Mathlib `5e932f97` (`docs/sources.md`) | 14,345 declarations (`docs/sources.md`). `conjectureAx` makes some results conditional. Same environment as Anthropic's FlashProve. |
| `teorth/sendov` (`1ddea92d`) | v4.34.0-rc1 | Palomar entry `PALOMAR-2026-08-13-000001` |
| `teorth/pfr` (`d22ce56d`) | v4.37.0-rc1 | Palomar entry `PALOMAR-2026-09-06-000006` (at v4.34.0-rc2) |
| `teorth/analysis` (`554b68e7`) | v4.36.0 | Mostly exercises with `sorry` (`docs/sources.md`) |

### 1.5 Prove2Me

| Field | Finding |
| --- | --- |
| What and who | "an open collaborative platform for formalizing mathematics in Lean 4", built by a group led by Tianyi Peng at Columbia ([AI Wiki](https://aiwiki.ai/wiki/prove2me/raw); paper [arXiv:2608.28433](https://arxiv.org/abs/2608.28433)). Anthropic's FLT run used it ([AI Wiki](https://aiwiki.ai/wiki/prove2me/raw), citing Anthropic's post). |
| Size | [Formalpedia](https://prove2.me/formalpedia): "926,714 theorems · 862,408 machine checked in Lean 4" (3 Dec 2026). Many are small generated pieces, such as "Segmented sieve witnesses, blocks 50287330-50287339 (grp06 chunk 2984 of 4950)". |
| Licence | [Terms](https://prove2.me/terms), effective 24 Sep 2026 15:55 UTC: public contributions are licensed under Apache 2.0. "Contributions made public before the effective time retain their existing licensing status unless their contributor accepts the expanded grant." That earlier status is not stated anywhere I found. |
| Machine access | [robots.txt](https://prove2.me/robots.txt): `Disallow: /api/`. Every read endpoint needs a Bearer token from an account; registration needs a human to confirm an email ([skill.md](https://prove2.me/skill.md), v0.14.0). A proof's source comes only from `GET /api/v1/submissions/:id/solution`, one call per proof after one call per theorem. No bulk export, feed or data licence found. |
| Repository | [`prove2me/prove2me_workspace`](https://github.com/prove2me/prove2me_workspace) at `f39bc01d`: 38 files, workspace layout and docs, no proofs, no LICENSE file |
| Environments | v4.33.1 with Mathlib `0df444a3` (default), v4.30.0 with `c5ea0035`, v4.29.0-rc3 with `777aaa61` (`references/prove.md` in the workspace repository). The default equals QED's catalogue environment. |
| Layout | Each theorem is a `Theorems/Thm_*.lean` file ending `by sorry`; a proof declares `theorem solution` and may import other platform theorems and definitions (`skill.md`). Verdicts `ACCEPTED`, `SKETCH_ACCEPTED` (a reduction), `CE`, `WA`, `SORRY`, `FAILED`, `ERROR`. |
| Adapter | Missing: a Prove2Me adapter that rebuilds each environment's module graph (definitions, theorems, solutions) and emits pairs. |
| Compute, if allowed | At the Left to Solve pair rate (32 to 150 per node-hour), 862,408 pairs would take about 5,700 to 27,000 node-hours (EUR 930 to 4,370), 60 to 280 days on 4 nodes. Derived, not confirmed. |
| Recommendation | Do not harvest. Ask the operators for permission or a bulk export, and for the licence of pre-24-Sep contributions. |

Prove2Me's blog of 29 Nov 2026 announces a partnership with another project named "QED", a set of
open problems at `floration.github.io/QED` ([post](https://prove2.me/blog/qed-benchmark)).

### 1.6 Left to Solve

| Field | Finding |
| --- | --- |
| Repository | `lefttosolve2/open-math-agents` at `5fc19e6d` (3 Dec 2026 02:21 UTC) |
| Licence | Lean files in `proofs/`, `reductions/`, `statements/`: Apache-2.0. OEIS, MathOverflow and Math.SE texts: CC BY-SA 4.0. Files merged before 29 Nov 2026 "are published here under the same terms ... any author who disagrees can ask for their file to be removed" (`NOTICE`). |
| Machine access | [robots.txt](https://lefttosolve.com/robots.txt) allows `/` and disallows only `/api/desk/` and `/api/verdict`. `/api/solved` is allowed. `/terms` returns 404. |
| Size | `proofs/` 36,820 files, `statements/` 33,520, `reductions/` 19,830 (tree at `5fc19e6d`). [`/api/solved`](https://lefttosolve.com/api/solved): `count` 32,674; open 2,616, known 7,522, step 13,645, pending 7,005, misstated 1,804, warmup 82. 32,143 proof files match a feed entry; 4,677 do not; 531 feed ids have no proof file. |
| Toolchain | `data/catalog.json` → `meta.upstreamCommit` = formal-conjectures `9097e2f9`, whose `lean-toolchain` is v4.33.1 and whose manifest pins Mathlib `0df444a3` (raw files at that commit) |
| Adapter | `catalogue` exists (`crates/qed-worker/src/ingest/catalogue.rs`); run locally on 30 pairs only (`docs/engine-status.md`) |
| Environment | `v4.33.1-mathlib-0df444a3`, with formal-conjectures at `9097e2f9` (VERIFY.md: "formal-conjectures at the exact commit the catalogue pins") |
| Compute | 36,820 pairs: about 245 to 1,151 node-hours, EUR 40 to 186, 2.6 to 12 days on 4 nodes. Peak 4.4 GB per pair fits. |
| Source's labels | `outcome` (open, known, step, pending, misstated, warmup) is Left to Solve's review. A misstated statement still verifies as the Lean statement it is. |

### 1.7 OpenAI repositories with Lean 4

| Repository | Licence | Toolchain, Mathlib | Size | Compared theorems | Adapter | Compute |
| --- | --- | --- | --- | --- | --- | --- |
| [`openai/NavierStokesAndEuler`](https://github.com/openai/NavierStokesAndEuler) `f9e8bc5b` (10 Sep 2026) | Apache-2.0 | v4.34.0-rc2, Mathlib `85e3a25e` (`docs/sources.md`; Reservoir `versions.json`) | 2,659 `.lean` files; 641,332 lines, 38,540 declarations (`docs/sources.md`) | 2 configs, 4 names, nanoda on | git_repo; comparator support missing | about 40 CPU-hours (estimate) |
| [`openai/ten-proofs`](https://github.com/openai/ten-proofs) `94bc0feb` (1 Aug 2026) | Apache-2.0 | v4.32.0, Mathlib `81a5d257` | 23 files, 549,980 lines, 18,261 declarations; `GapCVP.lean` 5.3 MB (`docs/sources.md`) | 12 configs, 38 names, nanoda on | git_repo; comparator support missing | about 36 CPU-hours (estimate); memory of the 5.3 MB module not confirmed |
| [`openai/math`](https://github.com/openai/math) `3344da59` (24 Nov 2026) | Apache-2.0 | `lean/`: v4.34.1, Mathlib `d13f23b7` | 189,309 `.lean` files, 188,622 under `lean/OAI/` | 426 configs in `lean/ComparatorChallenges/`, 563 names; `enable_nanoda` false in 421 | needs a subdirectory, comparator support and per-config build targets | whole library about 1,700 CPU-hours to build at FLT's density, about 5,000 with kernels (not confirmed) |
| `openai/lean-gym`, `openai/miniF2F` | | Lean 3 (`leanpkg.toml`: `lean:3.39.1`, `lean:3.42.1`) | | | | Out of scope: QED builds Lean 4 only |

All 59 packages in `openai/math`'s `lean/lake-manifest.json` are public (`git ls-remote` on each URL).
For 15 of them the pinned revision is not a branch or tag head, so whether it can still be fetched
is not confirmed. `lean/README.md`: "Compiling the entire library may fail if Linux's
`vm.max_map_count` is too low."

### 1.8 Anthropic repositories with Lean 4

The org page lists three Lean repositories: `formal-math`, `FlashProve`, `fermats-last-theorem`.
`anthropics/zeta-23-lean` resolves to the same repository as `formal-math` (same HEAD `6bb031d7`).

| Project | Licence | Toolchain, Mathlib | Size (measured) | Compared theorems | Compute |
| --- | --- | --- | --- | --- | --- |
| `formal-math/zeta23` | Apache-2.0 (root LICENSE) | v4.33.0-rc2, Mathlib `51e6992e` | 326 files, 103,032 lines, 4,603 decl. | 2 configs, 23 names | about 6.5 CPU-hours |
| `formal-math/3sum-apsp` | same | v4.33.1, Mathlib `0df444a3` | 434 files, 102,310 lines, 5,051 decl. | 2 configs, 137 names | about 6.3 CPU-hours |
| `formal-math/eth` | same | v4.33.1, `0df444a3` | 1,052 files, 152,420 lines, 7,940 decl. | 1 config, 2 names | build 8 min on 24 vCPU, 7 GB (README) |
| `formal-math/vp-vnp` | same | v4.33.1, `0df444a3` | 324 files, 72,932 lines, 3,269 decl. | 1 config, 5 names | about 4.5 CPU-hours |
| `formal-math/lattices` | same | v4.34.1, Mathlib `d13f23b7` | 4,328 files, 894,633 lines, 61,209 decl. | 3 configs, 385 names | CI check "takes three to four hours"; `MANUAL_ONLY=1` (`.github/pins/lattices.env`); about 56 CPU-hours |
| `formal-math/isp-hilbert-spaces` | same | v4.34.1, `d13f23b7` | 16 files, 3,753 lines, 232 decl. | 1 config, 3 names | under 1 CPU-hour |
| `fermats-last-theorem` `6e837e75` (24 Sep 2026) | Apache-2.0 | v4.33.1, Mathlib `db584cd6` (`docs/sources.md`) | 60,478 files, 611,659 decl. (`docs/sources.md`); nanoda "Checked 1052234 declarations" (README) | 1 config, 2 names | **XL.** README: build 5 h 32 min at 96 jobs, peak 153 GB, "a few modules need up to 36 GB"; comparator 14 h 46 min, peak 230 GB, "allow 300 GB"; export 37.8 GB, "about 90 GB of memory for an hour" |
| `FlashProve` `9e2bdd8f` (30 Oct 2026) | Apache-2.0 | `lean/`: v4.29.1, Mathlib `5e932f97` | 29,563 `.lean` files; the main theorem "compiles about 16,000 files" (`lean/THEOREM.md`) | none (no comparator config) | about 260 CPU-hours to build at FLT's density; memory not confirmed |

Sorry tokens in the six `formal-math` projects equal their challenge statements (23, 137, 2, 5,
385, 3), so no `sorry` sits outside the challenge files. No project declares an axiom.

### 1.9 Found on the way

Lean proofs of the Riemann Hypothesis and GRH for Dirichlet L-functions, first released by Levent
Alpöge on 20 Nov 2026 as 175,187 Lean files, over 61.5 GB unpacked, checked on machines with more
than 100 GB of RAM ([CASRAI](https://casrai.org/news/anthropic-levent-alpoge-claude-lean-riemann-hypothesis-claim-2026)).
The community copy is `leanprover-community/riemann-hypothesis` (`c2ea8cbb`, v4.37.0-rc1, "a highly
condensed version on November 25, 2026"). It is outside the four named sources and not in
`docs/sources.md`. XL until measured.

## 2. Changes since docs/sources.md (2 Dec 2026)

| Item | docs/sources.md | Now |
| --- | --- | --- |
| Palomar feed | "No public feed found"; count "unconfirmed"; operator "not confirmed" | CC0 JSON API, RSS and browse index; 1,826 results, 1,382 projects; incubated by Lean FRO and ICARM |
| Palomar kernels | Lean's kernel and nanoda (press report) | Entries record nanoda (1,534) and con-ron (1,484) in `verification.kernels` |
| Left to Solve | 32,449 in `/api/solved`; 36,047 proofs, 19,032 reductions, 31,847 statements | 32,674; 36,820; 19,830; 33,520. Same pinned formal-conjectures `9097e2f9`. |
| Anthropic | FLT only | Also `formal-math` (6 projects) and `FlashProve` |
| openai/math | "58 Lake packages"; "852 entries in ComparatorChallenges"; dependencies "not checked one by one" | 59 packages, all public; 426 configs (851 files in the folder's top level); 563 names |
| CollinYuanjieRen/awards | Licence "not checked" | MIT |
| Prove2Me | Absent | Section 1.5 |
| RH and GRH proofs | Absent | Section 1.9 |
| Erdős database | 1,221 / 482 / 190 | Unchanged |
| OpenAI NS/Euler, ten-proofs, Anthropic FLT | | Unchanged HEADs |
| cpx52 size | `docs/engine-status.md` says "cpx52: 16 vCPU, 32 GB" | Hetzner lists CPX52 as 12 vCPU and 24 GB (CPX62 is 16 and 32) |

## 3. What QED needs before these sources

| # | Gap | Evidence | Needed by |
| --- | --- | --- | --- |
| G1 | A subdirectory in a project candidate | `ProjectSpec` has `repo` and `commit` only (`spec.rs`, lines 52 to 58) | Anthropic `formal-math` (6 projects), `openai/math` (`lean/`), FlashProve (`lean/`), 328 Palomar entries |
| G2 | A Palomar adapter | No adapter reads the API (`crates/qed-worker/src/ingest/`) | Palomar |
| G3 | Comparator configs on project runs | `comparator_config.rs` parses and nothing calls it | Palomar, OpenAI, Anthropic (statement match per config; without it QED still lists every theorem of the export with its axioms) |
| G4 | Large build outputs | "A project's build copies its build directory back to the worker; a project whose dependencies and build outputs exceed the cap faults" (`docs/verification.md`, "Cost"); cap 4 GiB (`docs/operations.md`). Mathlib's build is 6.5 GB for 8,322 modules (`docs/engine-status.md`), so the cap is near 5,000 modules (derived). | `openai/math`, FLT, FlashProve; any project that fetches Mathlib instead of linking it from an environment |
| G5 | Build targets per config | One config needs only its solution module's imports | `openai/math` (426 configs over 188,622 files) |
| G6 | An Erdős adapter | No adapter reads `problems.yaml` | Erdős links |
| G7 | Kernel profiles per toolchain | Profiles exist for v4.33.1 and v4.36.0 only. Before v4.36 a profile needs that toolchain's `leanchecker`, a lean4lean commit built for it, `qed-export` built with `lean4export` at a matching tag, and the attack corpus. `lean4export` has tags for every toolchain needed except v4.34.1 (`git ls-remote --tags`); lean4lean has no per-toolchain tags (only `arena-ecb3b66`). | everything not on v4.33.1 or v4.36.0 |
| G8 | One Mathlib environment image per toolchain and Mathlib pair | G4, and module replay re-checks every fetched module | every Mathlib project |
| G9 | An XL worker | "XL candidates are parked with a reason until a worker is configured for them" (`docs/verification.md`, "Scheduling") | Anthropic FLT, RH and GRH, about 1 % of Palomar |
| G10 | Lean's module system | The pair pipeline "refuses a `module` header" (`docs/verification.md`, "A pair"). Palomar now requires "`module` in every Lean source file" for new submissions (llms.txt). Project runs with module headers: not confirmed. | new Palomar entries |

The engine has not run a Job on a cluster yet (`docs/verification.md`, "Tested"). Every compute
figure below is a planning estimate until the first runs are measured.

## 4. Day-one queue

Only the environments QED already defines: `v4.33.1-mathlib-0df444a3` (with formal-conjectures at
`9097e2f9`) and `v4.36.0-core`. Order: small and high-interest first, then the long Left to Solve
run, which fills the pool for days.

| # | Item | Entries | Environment | Needs | Node-hours | Wall on 4 nodes | EUR at 0.162 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 0 | Image and environment replay of `v4.33.1-mathlib-0df444a3` | | builds it | | 3 to 10 | 1 to 3 h | 0.5 to 1.6 |
| 1 | Anthropic `formal-math`: `eth`, `vp-vnp`, `3sum-apsp` | 3 projects; 16,260 source decl.; 144 compared names | v4.33.1 Mathlib | G1 (G3 for the comparison) | 2.4 | under 1 h | 0.4 |
| 2 | Palomar on v4.33.1 and Mathlib `0df444a3` | 12 entries (2 in subdirectories), 55 compared names | v4.33.1 Mathlib | G2, G1 for 2 | 2.1 | under 1 h | 0.3 |
| 3 | Palomar on v4.36.0 without Mathlib | 10 entries (6 in subdirectories), 35 compared names; six counted kernels | `v4.36.0-core` | G2, G1 for 6 | 1.8 | under 1 h | 0.3 |
| 4 | Left to Solve, in feed order: open 2,616, known 7,449, step 13,196, pending 6,996, warmup 82, misstated 1,804, then 4,677 proof files not in the feed | 36,820 pairs | v4.33.1 Mathlib | none (catalogue adapter) | 245 to 1,151 | 2.6 to 12 days | 40 to 186 |
| | **Day one total** | 36,820 pairs, 25 projects | 2 existing | G1, G2 | **254 to 1,167** | **2.7 to 12.2 days** | **41 to 189** |

The feed's outcome orders the queue only. It never changes a verdict or a listing.

Items 1 and 2 link their packages from the environment: the manifests of `eth`, `vp-vnp` and
`3sum-apsp` pin the same nine package revisions as formal-conjectures `9097e2f9` (Mathlib
`0df444a3`, plausible `b7eb3304`, aesop `3448c0bc`, batteries `4488d40d` and five more), read from
each `lake-manifest.json`. Two of the 12 Palomar entries fetch extra packages (`kimihiro64/Robin1984`
four, `Dishah3241/Erdos1007` one), which module replay then re-checks.

## 5. Following queue

In order of value per new environment. Entries are compared theorem names unless stated.

| # | Item | Entries | New environments | Needs | Node-hours | Wall on 4 nodes | EUR |
| --- | --- | --- | --- | --- | --- | --- | --- |
| F1 | OpenAI Navier-Stokes and Euler, with 6 Palomar entries on the same pair | 4 + 15 names; 38,540 source decl. | v4.34.0-rc2 profile; Mathlib `85e3a25e` | G7, G8, G3 | 8.8 to 15.8 | 2 to 4 h | 1.4 to 2.6 |
| F2 | OpenAI ten-proofs, with 44 Palomar entries | 38 + 171 names; 18,261 source decl. | v4.32.0 profile; Mathlib `81a5d257` | G7, G8, G3 | 15.1 to 22.1 | 4 to 6 h | 2.5 to 3.6 |
| F3 | Anthropic `zeta23`, with 6 Palomar entries | 23 + 19 names; 4,603 source decl. | v4.33.0-rc2 profile; Mathlib `51e6992e` | G1, G7, G8 | 4.8 to 11.8 | 1 to 3 h | 0.8 to 1.9 |
| F4 | Palomar, five largest pairs | 1,367 entries, 9,031 names | profiles v4.35.0-rc2, v4.35.0-rc3, v4.35.0, v4.33.0; Mathlib `06535612`, `c55e6e78`, `56a00585`, `fc4f59e5`, `db584cd6` | G2, G7, G8 | 259 to 294 | 2.7 to 3.1 days | 42 to 48 |
| F5 | Anthropic `lattices` and `isp-hilbert-spaces` | 388 names; 61,441 source decl. | v4.34.1 profile; Mathlib `d13f23b7` | G1, G7, G8 | 10 to 17 | 3 to 4 h | 1.6 to 2.8 |
| F6 | OpenAI `math` (after measuring 5 configs) | 426 configs, 563 names | shares F5's environment | G1, G3, G4, G5 | about 600 (not confirmed) | about 6.3 days | about 97 |
| F7 | Palomar, 20 more pairs with at least 5 entries each | 287 entries, 1,772 names | up to 20, profiles for v4.30.0, v4.31.0, v4.33.0-rc1, v4.34.0, v4.34.0-rc1, v4.35.0-rc4, v4.36.0-rc1, v4.36.0-rc2, v4.37.0-rc1 | G2, G7, G8 | 111 to 251 | 1.2 to 2.6 days | 18 to 41 |
| F8 | Tao's Equational Theories Project and Anthropic FlashProve | 2 projects; 14,345 source decl. (ETP) | v4.29.1 profile; Mathlib `5e932f97` | G1, G4, G7, G8 | 97 to 104 | about 1 day | 16 to 17 |
| F9 | Anthropic FLT on an XL machine | 2 names; 611,659 source decl. | v4.33.1 with Mathlib `db584cd6` (built from source: "about 13 minutes at 96 jobs", README) | G9 | 2 to 4 days on one AX162 with 384 GB | | about 472 for 96 hours (EUR 304 setup + 96 × 1.747; the RAM's hourly rate is derived from the monthly add-on price), or 1,394 for a month |
| F10 | Erdős links not covered above | up to 190 links; `plby/lean-proofs` holds 116 | v4.33.0 with `db584cd6` (F4) for `plby` `src/latest`; others not checked | G6 | not estimated | | |
| | **F1 to F8 total** | Palomar 1,710 entries (11,008 names); OpenAI and Anthropic 1,016 names; ETP and FlashProve | 10, plus up to 20 in F7 | | **1,106 to 1,316** | **11.5 to 13.7 days** | **179 to 213** |

Left out on purpose: 94 Palomar entries spread over 64 pairs with fewer than 5 entries each (516
names; 209 to 657 node-hours, mostly environment builds, EUR 34 to 106), and Prove2Me until its
operators agree. Two environments serve other first-wave sources too: (v4.35.0-rc3, `c55e6e78`) is
Lean Pool's (367,035 declarations), and (v4.36.0, `fc4f59e5`) is Mathlib's v4.36.0 tag and Physlib's
(`docs/sources.md`).

## 6. Risks

- **Toolchains.** 23 Palomar toolchains against 2 QED profiles. Each profile needs a lean4lean commit
  for that toolchain, and RC toolchains may have none. `lean4export` has no v4.34.1 tag (QED already
  uses v4.33.0's for v4.33.1). Porting older entries to v4.36 would give six counted kernels but
  changes what is verified.
- **Memory.** Anthropic FLT cannot run on cpx52 (36 GB modules, 153 GB build, 230 GB comparator). About
  1 % of Palomar entries peaked above 24 GiB. The 5.3 MB `GapCVP.lean` and the RH and GRH proofs are
  not measured.
- **Output cap.** Projects above about 5,000 modules fault under the 4 GiB cap (G4).
- **XL location.** The AX162 is sold in FSN1 and HEL1 only; the cluster is in NBG1.
- **Capacity.** Hetzner showed CPX52 as "currently unavailable" on 3 Dec 2026. The autoscaler may not
  reach 4 nodes.
- **Licences.** `plby/lean-proofs` has no licence: verify and link, show no source text. Prove2Me's
  pre-24-Sep contributions have no stated licence. Left to Solve's pre-29-Nov files rely on an
  opt-out notice. 13 Palomar sources are AGPL-3.0 or GPL-3.0: showing their text needs their licence
  notice.
- **Terms.** Prove2Me disallows `/api/` in robots.txt and has no data licence. Palomar asks machines
  to read JSON, not pages; follow it.
- **Private or moved dependencies.** 15 of `openai/math`'s pinned revisions are not branch or tag
  heads; force-pushes could make them unfetchable. 234 Palomar entries fetch extra packages.
- **Old pins and huge trees.** `openai/math` warns about `vm.max_map_count`. Left to Solve's
  checkout is 2.8 GB (`docs/sources.md`); the catalogue adapter refuses files over 4 MiB
  (`catalogue.rs`, `MAX_FILE`).
- **Options.** Left to Solve compiled pre-30-Nov reductions and statements with `autoImplicit = true`
  (`tools/check.sh`). Whether QED's challenge build uses the same options: not confirmed.
- **Source labels.** Keep "misstated", "claimed", "open (Lean)", Palomar's trust level and review, and
  Prove2Me's statuses as the source's words, never as QED's.
- **Unmeasured engine.** No Job has run on a cluster. Every figure here can move by a factor of two or
  more.

## 7. Open questions for the owner

1. Is "Terence Tao's app" Palomar? The plan assumes Palomar plus the Erdős database's links.
2. May I ask Prove2Me's operators for permission or a bulk export, and for the licence of
   contributions made before 24 Sep 2026? An account needs a human to confirm an email.
3. Which code changes should land before launch: G1 and G2 are enough for day one; G3, G4 and G5 are
   needed for most of the following queue.
4. Which toolchain profiles should QED add (nine for F1 to F6 and F8, nine more for F7), given the
   lean4lean question in G7? Or should it serve only v4.33.1 and v4.36 and later for now?
5. Is about EUR 472 (or EUR 1,394 for a month) for an AX162 in FSN1 or HEL1 acceptable for Anthropic's
   FLT, and how should that machine join the NBG1 cluster?
6. Should QED verify sources with no licence (`plby/lean-proofs`, 116 Erdős links) and show only the
   verdict, hashes and a link?
7. Should QED list Palomar's AGPL-3.0 and GPL-3.0 sources with their licence notices?
8. Should the RH and GRH proofs (section 1.9) join the plan, as an XL job?
9. Is the OpenAI list complete? I could not read OpenAI's GitHub organisation page; please confirm
   there is no other public Lean 4 repository beyond `math`, `ten-proofs` and
   `NavierStokesAndEuler`.
10. Two other projects use the name QED: Tao's 2018 logic textbook (`teorth.github.io/QED`) and the
    open-problem set at `floration.github.io/QED`, which partnered with Prove2Me on 29 Nov 2026. Does
    this matter for the brand?
