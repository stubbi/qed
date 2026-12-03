# Sources

Status: research of 2 Dec 2026, for the ingest adapters in `crates/qed-worker` and the source pages
`/s/{source}`. Every row links to what was read. "Unconfirmed" marks what could not be checked.
Nothing here is a verdict: a source's own claim that something builds is never a listing.

## How the numbers were measured

| What | How |
| --- | --- |
| Repositories | `git clone --depth 1 --filter=blob:none` at HEAD on 2 Dec 2026, one new directory each, read as data. No code run, no build. Very large repositories were listed with `--no-checkout` and `git ls-tree`. |
| Declarations | `.lean` files, comments stripped, lines matching `^\s*(@[…])?(private\|protected\|nonrec\|noncomputable\|unsafe\|partial\|scoped)* (theorem\|lemma) <name>`. This counts source declarations. It misses generated ones (`@[simps]`, `to_additive`, macros) and includes statements closed by `sorry`. The count after export will differ. |
| `sorry`, `native_decide`, `axiom` | Tokens after stripping comments. They include deliberate Comparator holes, strings and test files. |
| Toolchain, Mathlib | `lean-toolchain`; `lake-manifest.json` (first 12 characters of `rev`, and `inputRev`). |

## The first ten to ingest

Value is size, trust interest and how often people look for it. Effort is S (one project, standard
build), M (one large project or many small checks in one environment), L (many environments or
non-standard layout), XL (needs hundreds of GB of memory).

| # | Source | Candidate kind | Size today | Value | Effort | Why here |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | Mathlib release tags | Project at tag | 193,558 theorem/lemma declarations in `Mathlib/` | Highest. Every other source builds on it. | M | One build per Lean release is reused by every later check; it also carries the famous-theorem lists `docs/100.yaml` and `docs/1000.yaml`. |
| 2 | formal-conjectures | Project at tag; statements for pairs | 3,246 `research solved`, 1,899 `research open` statements; 1,364 `formal_proof` links | High. Statement side of Left to Solve, Erdős entries and OpenAI's Navier–Stokes challenge. | S | Small, Apache-2.0, tagged per Lean release. |
| 3 | Left to Solve | Pairs (pinned formal-conjectures statement, `proofs/<id>.lean`) | 32,449 accepted results in `/api/solved`; 36,047 proof files | High. Largest pair set; the prototype already imports it. | M | One environment (formal-conjectures at a pinned commit), many small checks: a good PISA load. |
| 4 | PFR | Project at commit + Comparator config | 935 declarations; 6 compared theorems | High interest (Tao et al.), small. | S | Reference case for `formalization.yaml` + `comparator.json`, the format Palomar, OpenAI and Anthropic use. |
| 5 | OpenAI Navier–Stokes and Euler | Project at commit + 2 Comparator configs | 38,540 declarations, 2,659 files | Very high search interest (Millennium Prize problem, 2,157 Reservoir stars). | M | One project, static since 10 Sep 2026, standard Comparator layout. |
| 6 | Physlib | Project at tag | 21,534 declarations (Physlib, PhyslibAlpha, QuantumInfo) | Physics coverage; first-wave library. | S | Tags follow Lean releases; `pseudo` results exercise the conditional label. |
| 7 | CSLib | Project at tag | 3,702 declarations, 0 `sorry` | Computer science coverage; first-wave library. | S | Small, tags follow Lean releases. |
| 8 | Carleson | Project at commit + Comparator config | 2,614 declarations | High interest; complete except 3 stated `sorry`. | S | `formalization.yaml` names its own gaps, which tests per-theorem axiom reporting. |
| 9 | Lean Pool | Project at commit (284 sub-projects) | 367,035 declarations, 9.9 M lines | Breadth: 284 projects with per-project metadata and licences. | M | One build (~1.5 h by its README) yields hundreds of listed projects. |
| 10 | Erdős problems with Lean solutions | Projects and pairs at the linked commits | 482 problems marked solved in Lean; 190 with a link | Very high search interest. | L | Start with linked repositories that carry a licence and Comparator configs (OpenAI, williamjblair, linrock); add `plby/lean-proofs` after its licence is settled. |

Next wave, in order: Equational Theories Project (old toolchain), `openai/math` (189,309 Lean files,
225 catalogued results), `openai/ten-proofs`, Imperial FLT (conditional on 3 axioms), Reservoir sweep,
CS verification projects (Cedar, ArkLib, VCV-io, Veil, SampCert), Anthropic's FLT (XL), sphere packing
(after the complete proof is public), Palomar (when entries can be listed by machine), benchmark
statement sets (only with the maintainers' consent; see below).

## Adapters for the day-one queue (3 Dec 2026)

Internal: the registries' names appear here and in code only. Candidates are stored under neutral
sources, and each is listed under its repository's own project (or its directory's, ADR 0006) with
the repository's licence. Both adapters have a dry run that needs no database
(`qed-worker ingest-… --dry-run [--list] [--environments <env files or list>]`) and can answer from
recorded responses (`--recorded <dir>`; `crates/qed-worker/tests/record_responses.py` records
them, with each URL in the directory's `index.json`).

| Adapter | Internal label, public source | Reads | Candidate | Live dry run, 3 Dec 2026, with `v4.33.1-mathlib-0df444a3` and `v4.36.0-core` |
| --- | --- | --- | --- | --- |
| `ingest::palomar`, `qed-worker ingest-formalizations` | Palomar; source `formalizations`, "Formalizations in public repositories" | `GET data.palomar-registry.org/api/v1/results` page by page (a 409 lists again once), then each `/entries/<id>-v<n>.json`; 500 ms between requests by default, `Retry-After` and backoff on 429 and 5xx, 60 s timeout | One project per repository, commit and `source.project_path`, with every entry's `comparator_config_path` (relative to the directory); entries that share a subject are merged, and the cursor keeps the merge; the registry's trust level and review stay in internal provenance (`index_says`); authors as credit | 1,826 entries, 1,736 candidates: 22 to queue (12 on v4.33.1 with Mathlib `0df444a3`, 10 on v4.36.0 without Mathlib; 8 in a directory), 1,714 stored as skipped because no environment matches their toolchain and Mathlib, 0 refused. About 1,900 requests, 15 minutes |
| `ingest::erdos`, `qed-worker ingest-linked-solutions` | Erdős problem database (`teorth/erdosproblems`); source `linked-solutions`, "Lean solutions in public repositories" | `data/problems.yaml` at a pinned commit (default `5b5a9d2e`), then per linked repository and commit its root licence file, the `lean-toolchain` of each directory above the linked file, and the `lake-manifest.json` of the one that has it, from `raw.githubusercontent.com` | One project per repository, commit and the nearest directory above the linked file with a `lean-toolchain`; only GitHub links at a 40-digit commit, only repositories whose root licence QED recognises (Apache-2.0, MIT, BSD, ISC, MPL-2.0, GPL, LGPL, AGPL, CC0-1.0, CC-BY-4.0, Unlicense); problem numbers, links and the database's status (`database_status`) stay in internal provenance; problem texts are never copied | 190 links: 47 candidates, 5 to queue (all v4.33.1 with Mathlib `0df444a3`; 3 in a directory), 42 stored as skipped (no environment), 133 refused: 116 `plby/lean-proofs` and 4 other repositories without a licence at the root, 7 registry pages, 5 GitHub links without a commit, 1 Zenodo record |

Two subjects come from both adapters (`linrock/math-proofs` at `1571a487`, `erdos-973`, and at
`54f27258`, `erdos-689`): each source has its own candidate, so each is run twice. `linrock/math-proofs`
is MIT at both commits (its `LICENSE`), not Apache-2.0 as the table below read at another commit.

## Libraries

| Source | Owner, repository | Licence and redistribution | Toolchain, Mathlib (2 Dec 2026) | Size (measured) | Fetch | Candidate | Updates | Special |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Mathlib | leanprover-community, [mathlib4](https://github.com/leanprover-community/mathlib4) | Apache-2.0 ([LICENSE](https://github.com/leanprover-community/mathlib4/blob/master/LICENSE)). Redistribution allowed with the licence and notices kept. Credit: "Mathlib, the Mathlib community, Apache-2.0". | `master`: `v4.37.0-rc1` at `6b934b0b` (2 Dec). Latest stable tag `v4.36.0`. 396 tags. | `Mathlib/`: 8,739 files, 2,386,848 lines, 193,558 declarations (131,151 `theorem`, 62,407 `lemma`), 0 `axiom`. `Archive/` 920, `Counterexamples/` 418. | `git ls-remote --tags`; `lake exe cache get` for the build cache | Project at each `v4.X.Y` tag | A tag per Lean release (monthly); `master` daily | `MathlibTest/` has 133 `axiom` and 80 `sorry` tokens: never list it. `docs/100.yaml` (100 entries, 81 with a Mathlib declaration) and `docs/1000.yaml` (1,199 entries keyed by Wikidata QID, 221 with a declaration) map famous theorems to declarations. The old stats page [moved](https://leanprover-community.github.io/mathlib_stats.html) to mathlib.org (that page was not fetched: blocked). |
| Physlib (formerly PhysLean, earlier HepLean) | leanprover-community, [physlib](https://github.com/leanprover-community/physlib); site physlib.io | Apache-2.0 (LICENSE in repo). Credit: "Physlib contributors, Apache-2.0". | `v4.36.0`, Mathlib `v4.36.0` (`fc4f59e5`). README badge still says v4.35.0. 27 tags, newest `v4.36.0`. | `Physlib/` 742 files, 8,654 decl.; `PhyslibAlpha/` 856 files, 10,911; `QuantumInfo/` 81 files, 1,969. 0 `sorry`. | Tags | Project at tag; list the three libraries separately | Tag per Lean release | Results tagged `pseudo` depend on `Lean.ofReduceBool` by design (`Physlib/Meta/Pseudo.lean`): conditional. `PhyslibAlpha` has a lighter review process (README). The old names still resolve on [Reservoir](https://reservoir.lean-lang.org/@HEPLean/PhysLean). |
| CSLib | leanprover, [cslib](https://github.com/leanprover/cslib); site cslib.io | Apache-2.0. Credit: "CSLib contributors, Apache-2.0". | `v4.37.0-rc1`, Mathlib `c3e54abe`. 188 tags (releases and rcs). | `Cslib/` 327 files, 3,655 decl.; with tests 3,702; 0 `sorry`. | Tags | Project at tag | Tag per Lean release and rc | Depends on Mathlib; `openai/math` depends on it too. |

## Catalogues, registries and indexes

| Source | Owner, repository | Licence and redistribution | Toolchain, Mathlib | Size (measured) | Fetch | Candidate | Updates | Special |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| formal-conjectures | Google DeepMind, [formal-conjectures](https://github.com/google-deepmind/formal-conjectures) | Software Apache-2.0; other material CC BY 4.0; Wikipedia, MathOverflow, OEIS texts CC BY-SA 4.0 ([README, Licensing](https://github.com/google-deepmind/formal-conjectures#licensing)). Credit: "The Formal Conjectures Authors". | `v4.33.1`, Mathlib `v4.33.1` (`0df444a3`) | 2,223 files. Category attributes: 3,246 `research solved`, 1,899 `research open`, 3,098 `test`, 260 `textbook`. `formal_proof` attributes: 1,187 `lean4`, 172 `formal_conjectures`, 5 `other_system`. 208 links to palomar-registry.org. | Tags `v4.X.Y` on each toolchain change; immutable benchmark tags `bench-v{N}-lean4.X.Y` (one today: `bench-v1-lean4.27.0`) ([README, Versioning](https://github.com/google-deepmind/formal-conjectures#versioning)) | Project at tag (statements and short proofs); each `formal_proof using lean4 at "<url>"` is a lead to another project | Active (last commit 2 Dec 2026) | Statements are `sorry` by design. `native_decide` is allowed in `test` declarations (98 tokens) ([PROOFS.md](https://github.com/google-deepmind/formal-conjectures/blob/main/PROOFS.md)). For `research solved` it asks for a Palomar entry. AMS subject numbers in `@[category …, AMS n]` give MSC classes for free. |
| Left to Solve | Guillaume Baud and contributors, [lefttosolve2/open-math-agents](https://github.com/lefttosolve2/open-math-agents); site lefttosolve.com | Lean files in `proofs/`, `reductions/`, `statements/`: Apache-2.0; OEIS, MathOverflow, Math.SE texts: CC BY-SA 4.0; files merged before 29 Nov 2026 had no licence line and are published under the same terms with an opt-out ([NOTICE](https://github.com/lefttosolve2/open-math-agents/blob/main/NOTICE)). Credit: the GitHub account named in each proof header (solver of record). | Pinned formal-conjectures commit `9097e2f9` (`data/catalog.json` → `meta.upstreamCommit`); the toolchain is that commit's | `proofs/` 36,047 files, `reductions/` 19,032, `statements/` 31,847. [`/api/solved`](https://lefttosolve.com/api/solved): 32,449 entries (open 2,616, known 7,520, step 13,543, pending 6,884, misstated 1,804, warmup 82). | `GET https://lefttosolve.com/api/solved` (13.6 MB JSON) and the repository | Pairs: challenge = the pinned upstream declaration, solution = `proofs/<id>.lean`; reduction steps are pairs against `reductions/<id>.R<n>.lean` | Continuous (newest entry 2 Dec 2026, 12:06 UTC) | The checker edits the lakefile and enables `autoImplicit` for files merged before 30 Nov ([tools/check.sh](https://github.com/lefttosolve2/open-math-agents/blob/main/tools/check.sh)): QED must reproduce those options or record the fault. `outcome` labels (`misstated`, `known`) are the source's review, shown as the source's. Checkout is 2.8 GB. The architecture draft's "22,417 proofs" is out of date. |
| Palomar | palomar-registry.org (operator not confirmed; [press report](https://letsdatascience.com/news/palomar-opens-registry-for-lean-verified-mathematics-ec8cddcc) dates the opening to 18 Aug 2026 and cites Terence Tao's announcement) | Entries point to external repositories, each under its own licence. | Per entry | Entry ids such as `PALOMAR-2026-11-27-000063&version=1` appear 208 times in formal-conjectures and 7 times in the Erdős database. Total count: unconfirmed. | No public feed found. The home page could not be fetched (blocked). `PalomarRegistry/PalomarDatabase` exists in search results but is not publicly clonable (git asks for credentials). | Pairs (Challenge, Solution, `comparator.json`) at a pinned commit of a public repository | Unconfirmed | Submission format is public: [PalomarTemplate](https://github.com/PalomarRegistry/PalomarTemplate) (Apache-2.0, `v4.35.0-rc2`) and [formalization.yaml](https://github.com/mathlib-initiative/formalization.yaml) v0.4. Palomar runs Comparator, Lean's kernel and nanoda, an axiom check, then a language-model fidelity review and a research-interest threshold ([press report](https://letsdatascience.com/news/palomar-opens-registry-for-lean-verified-mathematics-ec8cddcc)). QED re-verifies and does not use the fidelity verdict. |
| Erdős problem database | Terence Tao and contributors, [teorth/erdosproblems](https://github.com/teorth/erdosproblems) | Apache-2.0. Problem texts belong to erdosproblems.com: link, do not copy. | n/a (YAML) | `data/problems.yaml`: 1,221 problems; `formal_status.state: Lean` for 482; 190 of those carry a `url`. Linked hosts: `plby/lean-proofs` 116, `CollinYuanjieRen/awards` 13, `williamjblair/lean-proofs` 10, `openai/math` 9, `linrock/math-proofs` 8, palomar-registry.org 7, `openai/ten-proofs` 3, others 1 or 2 each. | Read `problems.yaml` | Leads to projects and pairs; the statement side is usually formal-conjectures `ErdosProblems/<n>.lean` | Active (last commit 1 Dec 2026) | erdosproblems.com stopped showing statuses on 6 Oct 2026 ([STATISTICS.md](https://github.com/teorth/erdosproblems/blob/main/STATISTICS.md)). "open (Lean)" means a Lean solution exists that no person has digested yet ([CONTRIBUTING.md](https://github.com/teorth/erdosproblems/blob/main/CONTRIBUTING.md)): show the source's status as the source's. |
| Lean Pool | GitHub user Vilin97 and contributors, [Vilin97/lean-pool](https://github.com/Vilin97/lean-pool); [arXiv:2609.25199](https://arxiv.org/pdf/2609.25199) | Apache-2.0 overall; per project: 244 Apache-2.0, 43 MIT, 2 relicensed by the author ([NOTICE](https://github.com/Vilin97/lean-pool/blob/main/NOTICE)). Credit per project from `LeanPool/projects.yml`. | `v4.35.0-rc3`, Mathlib `v4.35.0-rc3` (`c55e6e78`) | README: 289 projects, 9,933,135 lines. Measured: 284 slugs in `projects.yml`, 22,324 files, 367,035 declarations, 3 `sorry` tokens. Provenance field: AI 167, human 71, mix 51. | Repository; `projects.yml` | Project at commit; one QED project per slug, each with its upstream commit | Last commit 7 Oct 2026 | `projects.yml` has `branch` (field), `main_declarations`, `license`, upstream `commit`: map straight to QED metadata. Projects are bumped to one toolchain, so one environment covers all. |
| Reservoir | leanprover organisation, [reservoir.lean-lang.org](https://reservoir.lean-lang.org/packages); index [leanprover/reservoir-index](https://github.com/leanprover/reservoir-index) | Per package; Reservoir only indexes packages with an OSI-approved licence ([inclusion criteria](https://reservoir.lean-lang.org/inclusion-criteria)). Measured: Apache-2.0 637, MIT 254, GPL-3.0 29, BSD-3-Clause 10, AGPL-3.0 7, other 32. | Per package (`versions.json` has `toolchain` and dependency revisions) | 969 packages with `metadata.json`; 635 depend on Mathlib in their latest version; 831 built at least once in Reservoir's testbed. | **Programmatic listing: clone `leanprover/reservoir-index`.** Each `<owner>/<name>/` has `metadata.json` (name, owner, description, license, stars, sources with `repoUrl`, `defaultBranch`), `versions.json` (revision, date, tag, toolchain, dependencies with `rev`) and `builds.json` (built, tested, toolchain, `runAt`, job URL). Small files with `{"alias": …}` record renames. Lake's client API is documented in [Lake.Reservoir](https://lean-lang.org/doc/api/Lake/Reservoir.html) (`/packages/<owner>/<name>`; base URL not stated there). | Projects at the revision of each version | Index updated "approximately daily" ([inclusion criteria](https://reservoir.lean-lang.org/inclusion-criteria)) | Criteria: public, not a fork, root `lake-manifest.json`, OSI licence, at least 2 stars. Many packages are tools (tactics, servers), not results: list only theorems the export contains, not packages. |
| SorryDB | [SorryDB/SorryDB](https://github.com/SorryDB/SorryDB) (crawler, Apache-2.0; the copy read was [julian/sorrydb](https://github.com/julian/sorrydb)); data [austinletson/sorrydb-data](https://github.com/austinletson/sorrydb-data); [arXiv:2603.02668](https://arxiv.org/abs/2603.02668) | Code Apache-2.0; no licence file seen in the data repository: unconfirmed. | Per sorry (each entry has repository, commit, Lean version, position) | Tasks from 78 projects; the paper evaluates a snapshot of 1,000 ([arXiv](https://arxiv.org/abs/2603.02668)); data files `sorry_database.json`, `deduplicated_sorries.json`. | Data repository | Open goals, not results. Useful only as challenges: a filled sorry becomes a pair | README says nightly; last data commit 4 Sep 2026 | Not a source of verified results. Low priority. |
| Annals of Mathematics statements | Imperial College London, [AnnalsChallenge](https://github.com/ImperialCollegeLondon/AnnalsChallenge) | Apache-2.0. Not accepting external statements. | `v4.33.0-rc1`, Mathlib `master` at `d1ddae43` | 50 paper files, 95 statements, all `sorry` | Repository; releases numbered `batch.breaking.non-breaking` | Challenges only. QED lists a theorem only when someone submits a solution that passes against the statement. | Last commit 13 Aug 2026 | Funded by Renaissance Philanthropy's AI for Math Fund (README). Good targets for the "pairs" page. |

## Landmark projects

| Source | Owner, repository | Licence | Toolchain, Mathlib | Size (measured) | Candidate | Status and updates | Special |
| --- | --- | --- | --- | --- | --- | --- | --- |
| PFR (Marton's conjecture) | Terence Tao, Yaël Dillies and 22 others, [teorth/pfr](https://github.com/teorth/pfr) | Apache-2.0 | `v4.37.0-rc1`, Mathlib `b5247b08` | 74 files, 935 decl. (`PFR/` 919, 0 `sorry`) | Project + Comparator pair (`PFRPalomar/Challenge.lean`, `Solution.lean`, `comparator.json` with 6 theorems) | Active (2 Dec 2026) | `formalization.yaml` gives MSC `11B30, 11P70, 20K01, 94A17`. Entropy statements are proved but not compared because the challenge may import only Lean core and Mathlib. |
| Carleson | Floris van Doorn and contributors, [fpvandoorn/carleson](https://github.com/fpvandoorn/carleson) | Apache-2.0 | `v4.36.0-rc1`, Mathlib `d8881435` | 128 files, 2,614 decl. | Project + Comparator pair (`Challenge.lean`) | Active (17 Nov 2026) | Its `formalization.yaml` states 3 `sorry` in `ToMathlib/RealInterpolation/LorentzInterpolation.lean`; only `carleson_hunt` depends on them, the compared theorems do not. |
| Navier–Stokes and Euler blow-up | OpenAI, [openai/NavierStokesAndEuler](https://github.com/openai/NavierStokesAndEuler); [post](https://openai.com/index/navier-stokes-solution/) of 8 Sep 2026 | Apache-2.0 | `v4.34.0-rc2`, Mathlib `v4.34.0-rc2` (`85e3a25e`) | 2,659 files, 641,332 lines, 38,540 decl.; `Euler/EulerProof.lean` is 1.05 MB | Project + 2 Comparator pairs (`ComparatorChallenges/NavierStokes.json`, `Euler.json`) | Static since 10 Sep 2026 | Challenge adapted from formal-conjectures' Navier–Stokes statement (ComparatorChallenges README). Left to Solve flags the result as "claimed": that is their label, not QED's. |
| OpenAI manuscript collection | OpenAI, [openai/math](https://github.com/openai/math) | Apache-2.0 | `lean/`: `v4.34.1`, Mathlib `d13f23b7` | 730 manuscripts in 375 families (README); 189,309 `.lean` files of 200,961 files; `lean/formalization.yaml` has 225 `declaration:` entries; 852 entries in `lean/ComparatorChallenges/`; full checkout about 4 GB | Pairs per Comparator config; not one whole-project build | Last commit 24 Nov 2026; changes listed in `history.md` | 58 Lake packages in the manifest, including `lana-agents/*`, `math-inc/strongpnt` and `cslib`: check that every one is public before queuing. Building the whole library can exhaust `vm.max_map_count` (`lean/README.md`). |
| Ten advances | OpenAI, [openai/ten-proofs](https://github.com/openai/ten-proofs) | Apache-2.0 | `v4.32.0`, Mathlib `v4.32.0` (`81a5d257`) | 23 files, 549,980 lines, 18,261 decl.; `GapCVP.lean` 5.3 MB | Project + Comparator pairs | Static (1 Aug 2026) | Single files over 5 MB: set per-file time limits accordingly. |
| Fermat's Last Theorem (Imperial) | Kevin Buzzard and contributors, [ImperialCollegeLondon/FLT](https://github.com/ImperialCollegeLondon/FLT) | Apache-2.0 | `v4.36.0-rc1`, Mathlib `625d8914` | 271 files, 2,241 decl., 60 `sorry` tokens | Project at commit | Ongoing, funded to Sep 2029 (README) | Three axioms in `FLT/Assumptions/` (`Odlyzko_statement`, `knownin1980s`, `Mazur_statement`): theorems that use them are conditional. |
| Fermat's Last Theorem (Anthropic) | Anthropic, [anthropics/fermats-last-theorem](https://github.com/anthropics/fermats-last-theorem) (Reservoir alias `anthropics/flt_e2e`, 1,340 stars) | Apache-2.0, NOTICE credits the Imperial FLT project and Mathlib; `ATTRIBUTION.md` lists files per source | Lean `4.33.1`, Mathlib `v4.33.0` (`db584cd6`) | 60,478 `.lean` files, 13.5 M lines, 611,659 decl. | Project + Comparator pair (`verification/comparator/Challenge.lean`) | "Research artifact. Not maintained" (README); last commit 24 Sep 2026 | README: build 5 h 32 min at 96 jobs, peak 153 GB memory, 67 GB under `.lake`; Comparator 14 h 46 min, peak 230 GB; export 37.8 GB; nanoda run with four speed patches. XL: plan a dedicated node before queuing. |
| Sphere packing in dimensions 8 and 24 | Birkbeck, Hariharan, Mehta, Lee (maintainers), [thefundamentaltheor3m/Sphere-Packing-Lean](https://github.com/thefundamentaltheor3m/Sphere-Packing-Lean) | Apache-2.0 | `v4.37.0-rc1`, Mathlib `v4.37.0-rc1` | Public repo: 75 files, 928 decl., 61 `sorry` tokens, 2 `axiom` | Project at commit | Math, Inc.'s Gauss finished both cases; that code was "reviewed on a private repository" and was not merged as of the [2 Mar 2026 blog post](https://leanprover-community.github.io/blog/posts/SpherePacking-1); EPFL reports ~200,000 lines for dimension 24 ([EPFL](https://actu.epfl.ch/news/prof-viazovska-s-proofs-of-sphere-packing-formaliz/)) | Ingest once the complete proof is public; today's public tree is not complete. |
| Equational Theories Project | Terence Tao and contributors, [teorth/equational_theories](https://github.com/teorth/equational_theories) | Apache-2.0 | `v4.29.1`, Mathlib `v4.29.1` (`5e932f97`) | 1,347 files, 166,892 lines, 14,345 decl.; 4,694 laws, so 22,028,942 ordered pairs of distinct laws | Project at commit | Last commit 22 Nov 2026 | `axiom conjectureAx (p : Prop) : p` in `EquationalResult.lean` marks conjectured results: conditional, never listed as proved. Many implications are generated; listing per implication needs a dedicated page type. Data checkout 440 MB. |
| Analysis I | Terence Tao, [teorth/analysis](https://github.com/teorth/analysis) | Apache-2.0 | `v4.36.0`, Mathlib `v4.36.0` | 109 files, 2,751 decl., 1,947 `sorry` (exercises by design) | Project | Active | Mostly exercises; low value for listing. |

## Erdős proof repositories

| Repository | Licence | Toolchain | Size (measured) | Layout | Note |
| --- | --- | --- | --- | --- | --- |
| [plby/lean-proofs](https://github.com/plby/lean-proofs) | **None at the root.** `src/latest/LICENSE` says only that some files from external sources are Apache-2.0. | `src/latest`: `v4.33.0`, Mathlib `v4.33.0` (`db584cd6`) | `src/latest`: 42,186 files, 410,789 decl., 787 `sorry` tokens; 900 Erdős directories; 649 Comparator configs | Copies per Mathlib version under `src/v4.24.0` … `src/v4.32.0`, `src/latest`; 1.1 GB | Largest Erdős source (116 database links, 173 formal-conjectures links). Ask the author for a licence before republishing statements or proofs; until then verify and link only. Files up to 4.7 MB (certificates). |
| [williamjblair/lean-proofs](https://github.com/williamjblair/lean-proofs) | MIT | `v4.33.0`, Mathlib `db584cd6` | 87 files, 1,031 decl. | Palomar challenge/solution directories, `proofs.yaml` | Ready for pairs. |
| [linrock/math-proofs](https://github.com/linrock/math-proofs) | Apache-2.0 | One Lake project per problem (41 `erdos-*` directories) | 863 files, 18,278 decl. | `Challenge.lean`, `Solution.lean`, `AxiomAudit.lean` per problem | 41 small projects: batch them. |
| [openai/math](https://github.com/openai/math), [openai/ten-proofs](https://github.com/openai/ten-proofs) | Apache-2.0 | see above | see above | Comparator configs | 12 database links. |
| `CollinYuanjieRen/awards` | Not checked | | | | 13 database links; check licence and layout. |

## Benchmarks and prover releases

QED lists only what it verified, so a benchmark statement file with `sorry` is a challenge, never an
entry. Two maintainers ask that solutions stay out of public view to avoid contamination; QED should
respect that and ask before listing.

| Source | Repository | Licence | Toolchain | Size | Proofs public? | Recommendation |
| --- | --- | --- | --- | --- | --- | --- |
| miniF2F (DeepMind fork) | [google-deepmind/miniF2F](https://github.com/google-deepmind/miniF2F) | Apache-2.0 | `v4.27.0` | 500 statements (`sorry`) | No | Challenge set only. |
| miniF2F-lean4 | [yangky11/miniF2F-lean4](https://github.com/yangky11/miniF2F-lean4) | MIT (Meta) | `v4.24.0` | 488 statements | No | Challenge set only. |
| PutnamBench | [trishullab/PutnamBench](https://github.com/trishullab/PutnamBench) | Apache-2.0 (Lean, Isabelle), MIT (Coq) | `lean4/`: `v4.33.1` | 672 Lean problems | The README says "Do not include proofs as confirmation in any public setting" and asks people not to write proofs without discussing it first | Do not list PutnamBench solutions without the maintainers' written consent. |
| ProofNet (Lean 4 port) | [rahul3613/ProofNet-lean4](https://github.com/rahul3613/ProofNet-lean4) | MIT | `v4.20.0` | 360 statements | No | Challenge set only. |
| formal-imo, formal-putnam-like | [google-deepmind/formal-imo](https://github.com/google-deepmind/formal-imo), `google-deepmind/formal-putnam-like` (Reservoir) | Apache-2.0 | `v4.27.0` | 317 IMO statements (310 `sorry`) | No | Challenge sets. |
| AlphaProof IMO 2024 | Linked from [DeepMind's post](https://deepmind.google/discover/blog/ai-solves-imo-problems-at-silver-medal-level) as `storage.googleapis.com/…/imo-2024-solutions/index.html` | Unconfirmed | Unconfirmed | Unconfirmed | The solutions page could not be fetched (blocked); `google-deepmind/alphaproof` is not publicly clonable | Check the page by hand; if it holds Lean files with a licence, they become pairs against formal-imo. |
| Aristotle, IMO 2025 | [harmonic-ai/IMO2025](https://github.com/harmonic-ai/IMO2025) | **No licence file** | `v4.20.0-rc5` | 13 files, 100 decl., 16 `native_decide` tokens | Yes | Verify and link; ask Harmonic for a licence before showing source text. `native_decide` makes results conditional. |
| Leanstral 1.5 | Mistral, [post](https://mistral.ai/news/leanstral-1-5/) of 2 Jul 2026 | Model Apache-2.0 | n/a | Reports 587/672 PutnamBench | No proof set found; [FLTEval](https://github.com/mistralai/FLTEval) and LeanstralSafeVerify are open | Nothing to ingest. |
| DeepSeek-Prover-V2 | [deepseek-ai/DeepSeek-Prover-V2](https://github.com/deepseek-ai/DeepSeek-Prover-V2) | Model licence; code MIT per README badge; no licence for the solutions archive: unconfirmed | Not pinned | `minif2f-solutions.zip`, 440 files | Yes, zipped | Low priority; ask before republishing. |
| Kimina-Prover Preview | [MoonshotAI/Kimina-Prover-Preview](https://github.com/MoonshotAI/Kimina-Prover-Preview) | No licence file | Not pinned | `minif2f_test_solved_filtered_0710.zip`, 34 files | Yes, "zipped to avoid contamination" (README) | Respect the intent: do not publish as indexable text. |
| Seed-Prover 1.0 and 1.5 | [ByteDance-Seed/Seed-Prover](https://github.com/ByteDance-Seed/Seed-Prover) | Apache-2.0 | IMO 2025 files "compiled under Lean v4.14.0"; no lakefiles | 553 `.lean` files outside the archives (12,250 decl.); archives `MiniF2F.zip` (62 files), `imo.zip` (248), `Putnam2025.zip` (44); `erdos_1051.lean` | Yes | L effort: environments must be reconstructed. Later wave. |

## Computer science and physics beyond CSLib and Physlib

From the Reservoir index (stars, licence, toolchain of the latest version) and light clones.

| Project | Repository | Licence | Toolchain | Size | Area |
| --- | --- | --- | --- | --- | --- |
| Cedar policy language | [cedar-policy/cedar-spec](https://github.com/cedar-policy/cedar-spec) | Apache-2.0 | `v4.36.0` | 409 `.lean` | Authorization policy language and its proofs |
| Aeneas | [AeneasVerif/aeneas](https://github.com/AeneasVerif/aeneas) | Apache-2.0 | `backends/lean/lean-toolchain` | 420 `.lean` | Rust verification; the Lean backend library and tests |
| Veil | [verse-lab/veil](https://github.com/verse-lab/veil) | Apache-2.0 | `v4.35.0` | 509 `.lean` | Transition-system verification |
| ArkLib | [Verified-zkEVM/ArkLib](https://github.com/Verified-zkEVM/ArkLib) | Apache-2.0 | `v4.36.0` | 1,724 `.lean` | Arguments of knowledge (cryptography) |
| VCV-io | [Verified-zkEVM/VCV-io](https://github.com/Verified-zkEVM/VCV-io) | Apache-2.0 | `v4.36.0` | 2,214 `.lean` | Cryptographic proofs, oracle computations |
| Clean | `Verified-zkEVM/Clean` (Reservoir) | MIT | `v4.35.0` | | Circuit DSL |
| SampCert | [leanprover/sampcert](https://github.com/leanprover/sampcert) | Apache-2.0 | `v4.34.1` | 108 `.lean` | Verified differential privacy |
| LNSym | `leanprover/lnsym` (Reservoir) | Apache-2.0 | `v4.35.0` | | Armv8 symbolic simulation |
| iris-lean | `leanprover-community/iris-lean` (Reservoir) | Apache-2.0 | not recorded | | Separation logic |
| Quantum error correction | `QECLean/QEC` (Reservoir) | Apache-2.0 | `v4.36.0-rc2` | | Quantum information |
| Quantum information and computation | `Hayata-Yamasaki-Group/Quantum` (Reservoir) | Apache-2.0 | `v4.29.0-rc6` | | Quantum information; depends on Comparator |
| quantumInfo | `Timeroot/quantumInfo` (Reservoir) | MIT | `v4.28.0` | | Now also in Physlib as `QuantumInfo/` |
| Cryptids | `google-deepmind/cryptids` (Reservoir) | Apache-2.0 | `v4.35.0-rc4` | | Described as "Some Cryptids and Lean proofs" |

## Community lists of public repositories

| List | Where | Machine-readable | Use |
| --- | --- | --- | --- |
| "Where are you writing Lean in public?" | [Zulip #general topic](https://leanprover-community.github.io/archive/stream/113488-general/topic/Where.20are.20you.20writing.20Lean.20in.20public.3F.20(share.20GitHub.20links).html), started 9 Oct 2025, about 43 repositories | No | Seed list; most are also on Reservoir. |
| Mathlib downstream projects | `scripts/downstream_repos.yml` in mathlib4, shown on [Lean projects](https://leanprover-community.github.io/lean_projects.html) (35 projects) | Yes (YAML) | Seed list of Mathlib-dependent projects. |
| 100 and 1000+ theorems | `docs/100.yaml`, `docs/1000.yaml` in mathlib4 (29 entries point outside Mathlib) | Yes (YAML, Wikidata QIDs) | Famous-theorem pages and `sameAs` links. |
| "Did you prove it?" | [community page](https://leanprover-community.github.io/did_you_prove_it.html) | n/a | The community's checklist for proof claims: repository, `lake build`, `#print axioms`, statement fidelity, expert review. QED automates the first three and states that it does not do the last two. |

## Formats QED should read natively

| Format | Used by | What it gives |
| --- | --- | --- |
| `comparator.json` (`challenge_module`, `solution_module`, `theorem_names`, `permitted_axioms`, optional `definition_names`, `external_kernels`) | PFR, Carleson, OpenAI, Anthropic, plby, linrock, Palomar | The pair to check, without guessing. |
| [`formalization.yaml`](https://github.com/mathlib-initiative/formalization.yaml) v0.4 (Apache-2.0 schema) | PFR, Carleson, OpenAI, Anthropic, williamjblair | Authors, licence, `classification.msc2020` and `arxiv`, `main_results` with declaration and file, sources with identifiers, automation methods. Show as the author's description. |
| `@[category …, AMS n, formal_proof using lean4 at "<url>"]` | formal-conjectures | Status label, MSC class, link to an external proof at a commit. |
| `LeanPool/projects.yml` | Lean Pool | Per-project branch, authors, licence, upstream commit, main declarations. |
| `data/problems.yaml` | Erdős database | Problem number, statuses, link to the formal solution. |
| `/api/solved` | Left to Solve | Problem id, solver, agent, model, PR URL, outcome. |
| `reservoir-index/<owner>/<name>/*.json` | Reservoir | Licence, repository, revisions, toolchains, dependency revisions, build results. |

## Licences and credit

| Licence | Can QED show statements and proofs? | What a page must carry |
| --- | --- | --- |
| Apache-2.0 | Yes | Copyright and attribution notices, a link to the licence, the NOTICE text if the source has one (Apache-2.0 §4). Credit line: "From {project} by {authors}. Apache-2.0. {repo}@{commit}". |
| MIT | Yes | The copyright notice and licence text (link). |
| CC BY 4.0 | Yes | Attribution with a link to the licence. |
| CC BY-SA 4.0 (OEIS, MathOverflow, Wikipedia texts) | Yes, as quoted text | Attribution and share-alike on that text. Simplest: link to the source instead of copying informal problem texts. |
| No licence | No by default | Verify, show the verdict, hashes and a link; ask the author for a licence before showing source text. Applies today to `plby/lean-proofs` (most files), `harmonic-ai/IMO2025`, Kimina's archive, DeepSeek's archive (unconfirmed). |
| Explicit request not to publish (PutnamBench, Kimina) | Ask first | Treat as no licence until the maintainers agree. |

## Classification

Prefer the source's own label, then fall back to the module path.

1. `formalization.yaml` → `classification.msc2020` and `arxiv` (PFR, Anthropic FLT `11D41`, OpenAI).
2. formal-conjectures `AMS n` (the two-digit MSC class).
3. Lean Pool `branch` (free text such as "number theory"): map by name to the table below.
4. Module path, with the tables below.

MSC2020 names are from the [list of first-level areas](https://en.wikipedia.org/wiki/Mathematics_Subject_Classification); the
classification itself is CC BY-NC-SA 4.0 ([msc2020.org](https://msc2020.org/)). Codes alone are fine to store; check
with the owner whether showing the names fits the non-commercial clause.

### Mathlib top-level directories to MSC 2020

Declaration counts measured at `6b934b0b`.

| Directory | Files | Decl. | MSC 2020 | Subfolder overrides |
| --- | --- | --- | --- | --- |
| `Algebra` | 1,411 | 30,369 | 08 General algebraic systems | `Order` 06; `Group`, `GroupWithZero` 20; `Ring` 16 (13 when commutative); `Field` 12; `Module` 16; `Lie` 17; `Homology`, `Category` 18; `Polynomial`, `MvPolynomial` 12; `BigOperators` 05; `Star` 46 |
| `Analysis` | 820 | 23,932 | 26 Real functions | `SpecialFunctions` 33; `Normed`, `InnerProductSpace`, `LocallyConvex`, `CStarAlgebra`, `VonNeumannAlgebra`, `Distribution` 46; `Complex`, `Analytic`, `Meromorphic` 30; `Convex` 52; `Asymptotics` 41; `Fourier` 42; `ODE` 34; `BoxIntegral` 28 |
| `Topology` | 707 | 17,567 | 54 General topology | `Algebra` 22; `Homotopy` 55; `Category` 18 |
| `Data` | 657 | 17,490 | none at the top: by subfolder | `Nat`, `Int`, `Rat` 11; `Real`, `EReal`, `ENNReal` 26; `Complex` 30; `Matrix` 15; `Set`, `Finset`, `Multiset`, `Fintype`, `Fin` 05 or 03 by content; `List`, `Seq` 68 |
| `RingTheory` | 738 | 14,773 | 13 Commutative algebra | non-commutative files 16; `DedekindDomain`, `Valuation` also 11 |
| `CategoryTheory` | 1,141 | 12,692 | 18 Category theory; homological algebra | |
| `Order` | 335 | 11,756 | 06 Order, lattices, ordered algebraic structures | |
| `LinearAlgebra` | 392 | 10,241 | 15 Linear and multilinear algebra; matrix theory | `QuadraticForm` 11; `RootSystem` 17; `AffineSpace` 51 |
| `MeasureTheory` | 343 | 10,073 | 28 Measure and integration | |
| `Combinatorics` | 192 | 6,160 | 05 Combinatorics | |
| `NumberTheory` | 258 | 6,050 | 11 Number theory | |
| `Geometry` | 169 | 4,966 | 51 Geometry | `Manifold` 53, 57, 58; `Convex` 52; `RingedSpace` 14 |
| `GroupTheory` | 178 | 4,364 | 20 Group theory and generalizations | |
| `Probability` | 140 | 3,516 | 60 Probability theory and stochastic processes | |
| `AlgebraicGeometry` | 141 | 3,245 | 14 Algebraic geometry | |
| `SetTheory` | 56 | 2,732 | 03 Mathematical logic and foundations | |
| `FieldTheory` | 87 | 2,274 | 12 Field theory and polynomials | |
| `Basic` | 52 | 2,186 | by subfolder | `Logic` 03; `Complex` 30; `NNReal`, `ENNReal` 26; `Finite`, `Countable` 03 |
| `AlgebraicTopology` | 167 | 1,920 | 55 Algebraic topology | |
| `Logic` | 47 | 1,433 | 03 | |
| `Computability` | 29 | 1,181 | 03 and 68 | |
| `ModelTheory` | 34 | 1,007 | 03 | |
| `RepresentationTheory` | 45 | 997 | 20 | |
| `Dynamics` | 37 | 754 | 37 Dynamical systems and ergodic theory | |
| `InformationTheory` | 9 | 138 | 94 Information and communication, circuits | |
| `Condensed` | 32 | 87 | 18 | |
| `Control` | 25 | 211 | 68 Computer science | Monads and functors, not control theory (93) |
| `Tactic`, `Lean`, `Util`, `Testing`, `Deprecated` | 495 | 1,444 | none | Infrastructure: do not show under a field |
| `Archive`, `Counterexamples` (outside `Mathlib/`) | 118 | 1,338 | by content | `Archive/Imo` is competition problems: tag "competition" |

### Physlib directories to physics areas

Use arXiv categories ([taxonomy](https://arxiv.org/category_taxonomy)) as the physics label and MSC 70–86 for cross-listing
with mathematics. `PhyslibAlpha` has the same folder names and maps the same way.

| Directory | Decl. | Area | arXiv | MSC |
| --- | --- | --- | --- | --- |
| `Relativity` | 1,577 | Special and general relativity | gr-qc | 83 |
| `QFT` | 1,179 | Quantum field theory | hep-th | 81 |
| `Mathematics` | 985 | Mathematics used by the library | math-ph | by content |
| `SpaceAndTime` | 954 | Space-time foundations | gr-qc, math-ph | 83 |
| `QuantumMechanics` | 953 | Quantum mechanics | quant-ph | 81 |
| `Particles` | 936 | Particle physics | hep-ph | 81 |
| `ClassicalMechanics` | 546 | Classical mechanics | physics.class-ph | 70 |
| `Electromagnetism` | 359 | Electromagnetism | physics.class-ph | 78 |
| `ProbabilisticTheory` | 300 | Probability in physics | math-ph | 60, 81 |
| `Units` | 272 | Units and dimensions | physics.gen-ph | none |
| `StringTheory` | 180 | String theory | hep-th | 81 |
| `StatisticalMechanics` | 144 | Statistical mechanics | cond-mat.stat-mech | 82 |
| `Cosmology` | 108 | Cosmology | astro-ph.CO | 83, 85 |
| `CondensedMatter` | 88 | Condensed matter | cond-mat | 82 |
| `ClassicalFieldTheory` | 26 | Classical field theory | math-ph | 70 |
| `Thermodynamics` | 24 | Thermodynamics | cond-mat.stat-mech | 80 |
| `FluidDynamics` | 12 | Fluid dynamics | physics.flu-dyn | 76 |
| `Optics` | 11 | Optics | physics.optics | 78 |
| `QuantumInfo` (library) | 1,969 | Quantum information | quant-ph | 81, 94 |

### CSLib directories to ACM CCS 2012

Top-level CCS names from [ACM's introduction](https://www.acm.org/publications/class-2012-intro); second-level names are from
the CCS tree and should be checked against the ACM's published SKOS file before shipping (not fetched).

| Directory | Decl. | ACM CCS 2012 | MSC |
| --- | --- | --- | --- |
| `Foundations` | 1,318 | Theory of computation → Logic; Semantics and reasoning | 03, 68 |
| `Computability` | 1,064 | Theory of computation → Models of computation; Formal languages and automata theory; Computational complexity and cryptography | 03, 68 |
| `Languages` | 570 | Theory of computation → Semantics and reasoning; Software and its engineering → programming languages | 68 |
| `Logics` | 409 | Theory of computation → Logic (modal, linear, Kleene algebra) | 03 |
| `Algorithms` | 131 | Theory of computation → Design and analysis of algorithms | 68 |
| `Crypto` | 85 | Security and privacy → Cryptography | 94 |
| `MachineLearning` | 55 | Computing methodologies → Machine learning | 68 |
| `Probability` | 23 | Mathematics of computing → Probability and statistics | 60 |

Other CS projects: Cedar, Aeneas, Veil → Software and its engineering → software verification; ArkLib, VCV-io, Clean →
Security and privacy → cryptography; SampCert → Security and privacy (differential privacy).

## Could not confirm

| Item | Why |
| --- | --- |
| Palomar's operator, entry count, feed, and whether every entry's repository is public | Home page fetch blocked; `PalomarRegistry/PalomarDatabase` needs credentials. Entries cite public GitHub snapshots per the press report. |
| AlphaProof's Lean files and their licence | Solutions page fetch blocked. |
| Mathlib's official statistics | `mathlib.org/mathlib_stats.html` fetch blocked; numbers above are measured. |
| Reservoir's HTTP API base URL | Not stated in Lake's docs; use the index repository. |
| Whether all 58 dependencies of `openai/math` are public | Not checked one by one. |
| Licences of `CollinYuanjieRen/awards`, DeepSeek's solution archive, SorryDB data | Not checked or no licence file found. |
