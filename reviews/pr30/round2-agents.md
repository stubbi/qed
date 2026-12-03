# Round 2, lens: the experience of agents, stubbi/qed PR #30

Reviewer: fresh agent, 3 Dec 2026. Head under review: `bcc6ea0`. `git fetch origin` before and
after the review: `origin/integration` is still `bcc6ea0`. Verdict: not clean (2 High, 4 Medium,
6 Low).

## Method

- Built `qed-web` and `qed-worker` in the shared target. Hard links to the two binaries were run
  from `/tmp/agt2/bin`. Own Postgres 16 on a Unix socket (port 55489). qed-web on 127.0.0.1:8456.
- Seed, following `docs/integration.md` "End to end", plus the cases this round asks for:
  - the demo project (v4.36.0, six kernels) with `submit-project --local`: 5 verified,
    `Demo.uses_axiom` conditional on `Demo.big`, `Demo.todo` incomplete;
  - a private copy `hiddenlab` with an extra `Demo.secret_hidden_lemma`, marked private before the
    drain;
  - a proof pair (`Corpus.add_zero_right`, v4.36.0), a disproof pair (`Corpus.all_zero`:
    `∀ n : Nat, n = 0`, refuted), a second disproof with searchable words (`Corpus.reverse_self`),
    and a pair on v4.33.1 (`Corpus.zero_add_left`, 2 counted and advisory kernels). Pairs were
    queued in the engine's format by SQL, under a `corpus` source and project;
  - a re-check that failed: project `rechk` (`Rechk.mul_comm'`, `Rechk.append_nil'`) passed, then
    was run again in the same environment id with `lean-default` replaced by `/bin/false`. The
    worker recorded `fail`, and `record.rs` took the listing back (status `failed`);
  - `drain`, `sign-head`, `verify-log`: 8 entries, every link checks, head signature valid;
  - two DOIs and two disagreeing model reviews inserted by SQL (on `Demo.add_comm'` and on the
    disproof).
- Acted as an agent with only the skill, `/mcp` and `/api/v1`. Every call is recorded with status,
  latency, size and answer in `pr30/round2-agents-calls.jsonl`: 294 calls, 234 MCP and 60 REST.
- Scratch, Postgres, qed-web and the hard links are removed.

## Round 1 findings at this head

| Finding | State |
| --- | --- |
| AGT-1 | Partly fixed. Stored statements now read like source (`∀ (a b : Nat), a + b = b + a`). Text matching still fails for every statement without a name of three or more letters: AGT2-1 |
| AGT-2 | Fixed. `commutative`, `Addition`, `doubling`, `reversed twice` find their theorems over MCP and REST |
| AGT-3 | Fixed as far as it can be run here. `lean-toolchain` is read at submission and stored (`payload.toolchain = leanprover/lean4:v4.36.0`). v4.37.0-rc2 is refused with `unsupported_toolchain`, no file with `no_toolchain`, each with a next step. A `skipped` candidate is queued again on resubmission (new `resubmission` job). No GitHub repository was run end to end: the v4.36.0 repositories found need Mathlib |
| AGT-4 | Fixed. The `/log` commands, run verbatim, print `Signature Verified Successfully` and `every entry hash matches`. `public_key_url` serves the head's own key |
| AGT-5 | Fixed. `get_submission` answered `queue_position: 1` |
| AGT-6 | Fixed for every answer I sent. 30 REST operation and status pairs fit `/api/openapi.json`, with no undeclared field. This includes pairs, disproofs, a delisted theorem, DOIs, model reviews, a submission with runs, hash lookups, run files and errors. 17 MCP tools fit their output schemas. Gaps are in AGT2-11 |
| AGT-7 | Fixed. In 44 argument cases, every wrong type, out-of-range value, unknown argument and missing argument was refused with `bad_request`, naming the argument, the rule and the value. Unknown tools get `not_found` with the list of tools |
| AGT-8 | Fixed, except a running run (AGT2-5). Builds and status are tracked by #32 |
| AGT-9 | Fixed for conditional theorems: `runs[].kernels` shows con-leche and con-ron `declined`. The opposite contradiction is new for delisted theorems: AGT2-3 |
| AGT-10 | Fixed. `/mcp.md` lists all 17 tools; `/api.md` lists all 21 routes; `/llms.txt` has no pair wording. Gaps are in AGT2-4 and AGT2-11 |
| AGT-11 | Top-level `not_supported` fixed. Counting refused submissions is in the follow-up list |
| AGT-12 | Fixed for DOIs, model reviews, `statement_sha256` and `unchecked`. New gaps in the skill: AGT2-2 and AGT2-4 |
| AGT-13 | In the follow-up list, unchanged. `initialize` and `/server.json` say `2026.12.22341+bcc6ea0`; `/api/v1/version` says `{"version":"0.1.0","commit":null,"built_at":null,"tag":null,"images":{}}` |
| AGT-14 | Fixed. `/api/v1/projects/CORPUS` answers 200; `corpu` gets `did_you_mean: ["corpus"]` |

## Findings

### AGT2-1. High. "Has this been proved already?" still answers "No match" for statements without a long name (AGT-1 remains)

Where: `crates/qed-core/src/read/search.rs:546-553`. Candidates for shape comparison come only from
`to_tsquery` over `words(shape)`. When the word list is empty, the loop breaks before any
comparison. `statement_tokens` (`search.rs:601-621`) keeps only tokens of three or more letters.
It drops `Prop`, and the shape spells `Nat` as `ℕ` (`statement.rs:153`), a single letter. A
statement over ℕ, ℤ, ℝ or `Prop` that mentions no library name of three or more letters has no
words. It is never compared, and only the whole-text md5 path (`search.rs:528-537`) can match it.

Evidence (MCP `find_statement`; the stored texts are shown in the Method section):

| Input | Answer |
| --- | --- |
| `theorem Demo.add_comm' (a b : Nat) : a + b = b + a` (the source) | No match |
| `(a b : Nat) : a + b = b + a`, `theorem t (a b : ℕ) : a + b = b + a`, `∀ a b : Nat, a + b = b + a` | No match |
| `∀ (a b : Nat), a + b = b + a` (the stored text, character for character) | Probably |
| `theorem q : ∃ n : Nat, n > 5` (`Demo.uses_axiom`), `theorem e (p : Prop) : p ∨ ¬p` (`Demo.em'`), `theorem t (n : Nat) : n * 1 = n` (`Demo.mul_one'`), `theorem t : ∀ n : Nat, n + 0 = n` (the proof pair) | No match |
| `theorem t (a b : Nat) : Demo.double (a + b) = …` (has a long name) | Probably |
| `theorem x (l : List Nat) : List.reverse (List.reverse l) = l` | Probably |

A second gap is under `¬`. `theorem t : ¬∀ (l : List Nat), List.reverse l = l` answers Probably.
`¬ ∀ l : List Nat, List.reverse l = l` and `¬(∀ (l : List Nat), List.reverse l = l)` answer No
match, with similar scores of 0.73 and 0.85. REST `GET /api/v1/statements/find` gives the same
answers. The tests send only statements that hold `Nat.Prime` (`tests/review.rs:227, 385, 425`).

Impact: the first step of the skill, and the reason `find_statement` exists, fails for the most
common short statements. The answer says no match does not mean unproved, so the agent proves the
statement again.

Smallest fix: store a hash of each declaration's shape at record time, with an index, and look it
up by `shape(input)` before the word search. Normalise binders and parentheses under `¬` as at the
top level. Add a test that records the demo project through the worker and expects `same_statement`
for `theorem t (a b : ℕ) : a + b = b + a`.

### AGT2-2. High. Neither the skill nor the agent docs say what `polarity` means, and the skill's report template states a disproof as a proof

Where:
- `skill/qed/SKILL.md`: no `polarity`, `disproof` or `negation` anywhere (grep is empty). The
  status table (line 64) says `verified` means the theorem passed. "Reporting to a person"
  (lines 108-114) gives "QED verified `<name>` … every kernel that counts … accepted it".
- The `search_theorems` and `get_theorem` descriptions (`mcp.rs:246, 262`), the MCP `instructions`
  (`mcp.rs:695-699`), `docs/mcp.md` and `docs/api.md` do not mention it either. Only the output
  schema's field description and the `note` of `get_theorem` explain it. Search items have no
  `note`.

Evidence:
- `search_theorems {"query":"zero"}` returns `Corpus.all_zero`, with `status: "verified"`,
  `polarity: "disproof"` and `statement: "theorem QED.disproof : ¬∀ (n : Nat), n = 0"`.
- An agent that follows the skill reports "QED verified `Corpus.all_zero` in Test corpus …; every
  kernel that counts for its Lean version accepted it". In fact QED verified that the statement
  named `Corpus.all_zero` is false.
- The page, the markdown resource ("# Disproof of Corpus.all_zero", "Status: verified disproof")
  and the BibTeX say it right. Only the agent's guide does not.

AGENTS.md principle 2 and the Rules ("Words such as 'solves' … only about the exact Lean
statement") apply. Round 1's SEO-1 was Critical for the same mix-up on pages.

Smallest fix:
- In SKILL.md, add a row or paragraph on `polarity`: a `disproof` record proves the negation shown
  in `statement`, and the agent says "QED verified a disproof of X".
- Add a disproof example to "Reporting to a person".
- Name `polarity` in the `search_theorems`, `get_theorem` and `find_statement` descriptions, in
  docs/mcp.md and in docs/api.md.

### AGT2-3. Medium. A delisted theorem's record says every kernel accepted it, and gives the date of the old pass as the date of the run

Where:
- `crates/qed-core/src/db/record.rs:318-333` sets `status = 'failed'` and
  `latest_verification_id` to the failed run. `latest_declaration_id` stays.
- `crates/qed-web/src/api.rs:746` takes `kernel_verdicts`, `kernels_accepted` and `kernels` from
  that old declaration. `api.rs:819` serves `last_verified_at` of the pass.

Evidence (`get_theorem local-rechk-…/Rechk.mul_comm'` over MCP; REST is the same):

| Field | Value |
| --- | --- |
| `status` | `failed` |
| `listed` | `false` |
| `note` | "QED verified this theorem on …00:02:28Z. A re-check … on …00:05:12Z did not pass" |
| `verification` | the failed run, `result: fail`, `finished_at: …00:05:12Z` |
| `kernels_accepted` / `kernels` | 6 of 6 |
| `kernel_verdicts` | all six `accepted` |
| `last_verified_at` | `…00:02:28Z` |
| `runs[0].kernels` | Lean default `rejected`, the other five `not_run` |

- The skill tells agents to state "the date of the run behind it (`last_verified_at`)", so an
  agent gives the date of the pass for the failure.
- An agent that reads the tally reports that six kernels accepted a theorem that Lean's kernel
  just rejected.
- The site page does not show the stale tally.

Smallest fix:
- For a theorem whose latest verification is not the one its declaration came from, take the
  kernel verdicts from the latest run, as `runs[0]` already does.
- Document `last_verified_at` in `TheoremRecord` as the last passing run, and point the skill at
  `verification.finished_at` for the run behind the status.
- Add the case to `tests/disproof.rs` or a new test.

### AGT2-4. Medium. The skill and the tool list offer `check_lean` and search by meaning, which production does not run

Where:
- AGENTS.md "Technology": "PISA is not used".
- `docs/architecture.md:69`: "PISA … is not part of the launch".
- stubbi/cloud `qed-held:deploy/apps/qed/README.md:10` says the same, and no `QED_PISA_URL` is set.
- Even so:
  - `skill/qed/SKILL.md:56` tells agents "For a quick check of one file … call `check_lean`";
  - line 40 says "`similar_in_meaning` holds matches by meaning";
  - the tool description reads "Check one Lean file with PISA" (`mcp.rs:374`);
  - `/api.md` lists "POST /api/v1/check: Check one Lean file through PISA";
  - `/llms.txt` says "find theorems by Lean name, words or meaning".
- `skill/README.md` says "Mark a tool or field 'planned' until the site serves it; none is planned
  today."

Evidence:
- MCP `check_lean {"code":"theorem t : 1 + 1 = 2 := rfl"}` returns `isError`, `not_available`:
  "This server has no Lean checker configured". The error is good.
- Every `search_theorems` with a query returns `similar_in_meaning: []`.
- `/api/v1/status` answers `pisa: {"status": "not configured"}`.
- An agent that follows the skill spends a call on every check, and reads the empty list as "no
  theorem means this".

Smallest fix:
- Mark `check_lean` and `similar_in_meaning` as not available at launch in SKILL.md, the tool
  description, `/api.md` and `/llms.txt`, or drop the tool from `tools/list` while no checker is
  configured.
- Leave `similar_in_meaning` out when PISA is not configured, instead of sending `[]`.

### AGT2-5. Medium. A running run can be followed on the site but not over MCP or REST, and no issue tracks it

Where: `pages/submit.rs:193-216` links the live run (`running_for_candidate`). `/v/{run_id}` shows its
steps and logs as they happen. `api.rs:1603-1663` (`submission_json`) lists only sealed runs.
`sealed_verification` (`api.rs:1074-1092`) answers `not_found` for a run id.

Evidence: with a run in state `running` (two steps, the second running) on the stepchowfun
submission:

| Read | Answer |
| --- | --- |
| `/submit/fffddffa…` | "Running now", link `/v/0a0a0a0a-…` |
| `/v/0a0a0a0a-…` | 200, "Running · 1 of 2 steps passed", steps |
| MCP `get_submission` | `state: running`, `runs: []`, no run id |
| MCP `get_verification {"id": "0a0a0a0a-…"}` | `not_found`, "QED has no verification …" |
| REST `/api/v1/verifications/0a0a0a0a-…` | 404 |

AGENTS.md principle 5 applies. An agent that follows a long project build sees only "running" for
its whole length. It cannot read the build log that the site shows. #32 covers builds and status,
and #19 covers task handles. Neither covers a running run.

Smallest fix: put the running run's id and its steps so far into `get_submission`, and let
`get_verification` and `get_step_log` read a running run (with `result: null` and
`state: running`). Or open an issue that tracks it.

### AGT2-6. Medium. `find_statement` never tells an agent that QED holds a verified disproof of the statement it asks about

Where: a disproof record stores the solution's negation as its type and its `statement_sha256`
(`api.rs` `record_statement`; `record.rs` listing). `find_statement` compares the input only with
those (`search.rs:481-599`). The refuted claim is not indexed.

Evidence:
- `Corpus.reverse_self` is a verified disproof of `∀ l : List Nat, l.reverse = l`.
- `find_statement` with `theorem t (l : List Nat) : List.reverse l = l`, with
  `theorem t (l : List Nat) : l.reverse = l`, and with `∀ (l : List Nat), List.reverse l = l` each
  answers "No match. … does not mean it is unproved". `similar` holds only `Demo.reverse_reverse'`
  (0.76). The disproof is not even among the similar statements.
- Asking about the negation in the stored spelling finds it ("Probably").
- The tool's own purpose is "Call this before spending compute on a statement". An agent sent off
  to prove a statement that QED has refuted is the most expensive miss there is.

Smallest fix: index a disproof's target statement (the challenge's type, its hash and its shape)
beside the negation. When the input matches it, answer "QED verified a disproof of this
statement", with the item and `polarity: disproof` in a separate list such as `disproved`. Add a
test.

### AGT2-7. Low. A repository URL in other letter case starts a second candidate and run

`submit_repository` with `https://github.com/StepChowFun/Proofs.git` and the commit in capitals
answered `already_submitted: false` and made candidate `64f23874…`. Its external id is
`https://github.com/StepChowFun/Proofs@7275b25f…`. That is a second L-class job for the same project
(`repo_key github.com/stepchowfun/proofs`) and commit. `submit.rs:85-95` lowercases only the host.
`docs/mcp.md:62` and the tool description say the same repository and commit joins the existing
candidate. Fix: build the external id from the project's `repo_key` (lowercase owner and
repository on hosts that ignore case).

### AGT2-8. Low. On v4.33.1, one advisory kernel's verdict is missing from the API

The run of `Corpus.zero_add_left` (v4.33.1) has seven kernel steps, `kernel:lean-default-4.36`
among them (`claim.kernels`). `kernel_verdicts` and `get_verification.kernels` have six items:
the counted `lean-4.33.1` and the advisory `lean-default-4.36` are merged into one "Lean default"
(`kernels.rs:116`). `kernels_advisory` is 4, while 5 advisory kernels ran. `docs/api.md:69` says
"`kernel_verdicts` has one item per kernel of the run". If the v4.36 kernel rejected, an agent
would not see it in either list. Fix: keep the merge for the strip only, and list every kernel in
the API.

### AGT2-9. Low. A hash lookup that finds nothing says QED compared text

`find_statement {"statement_sha256": <Rechk.mul_comm'>}` and `{"type_sha256": …}` answer "No
match. QED compared the statement as text, so this does not mean it is unproved." No text was
given. Fix: give a hash-only miss its own sentence ("QED lists no theorem with this hash").

### AGT2-10. Low. MCP resources point the wrong way for unlisted and conditional theorems

- `resources/read` for a delisted or incomplete theorem (`Rechk.mul_comm%27`, `Demo.todo`) answers
  -32002 "QED lists no theorem at … Use the search_theorems tool". `search_theorems` cannot find
  unlisted theorems; `get_theorem` can.
- `/t/…/Rechk.mul_comm'.md` returns the HTML page.
- `resources/list` describes `Demo.uses_axiom` as "Verified by QED on 3 Dec 2026" with no word of
  `Demo.big`.

Fix: point to `get_theorem`, serve markdown for unlisted pages, and say "Conditional on …" in the
description.

### AGT2-11. Low. Error codes are incomplete in `/api.md`, and 405 has no envelope

`/api.md` (`pages/docs.rs:324`) lists 7 codes. `ErrorDetail` has 11, and `POST /api/v1/check`
answers 503 `not_available`, which is not among the 7. `unknown_witness`, `refused` and
`duplicate` are missing as well. `DELETE /api/v1/theorems` answers 405 with an empty body. Fix:
generate the code list from `ErrorDetail`, and give a 405 the envelope with the allowed methods.

### AGT2-12. Low. `verified_theorems` of a project counts conditional theorems

`list_projects` gives the demo project `verified_theorems: 6, conditional: 1`, for 5 verified and
1 conditional theorem. The schema has no description, so an agent reports 6 verified and 1
conditional. Fix: rename the field to `listed_theorems` in v1 additively, or describe it.

## What holds

- **Privacy.** No private record leaked in 66 site and REST reads, 22 MCP tool calls and 3
  resource methods. The only matches were 404 messages that echo the id that was asked for. The
  private log entry has `verification_id: null` and `result: private`. Hash lookups of the private
  statement find nothing. A submission linked to the private candidate answers `not_found`.
  `/api/v1/sources/local` counts only the public projects.
- **The chain over MCP alone.** `get_log_head`, then `get_log_entries` paged two at a time (four
  pages), then each entry's hash recomputed from the rule in the answer. The chain checks, and the
  last `entry_sha256` equals the signed head. `get_verification` gives each attestation. Its hash
  is SHA-256 of the attestation without `attestation_sha256`, sorted and compact, and it matches
  the entry. The recipe is in the theorem resource's commands, not in the tool description.
- **Errors.** Errors carry code, message and next. `did_you_mean` names theorems and projects.
  Submission refusals name the toolchain QED checks and what to do.
- **The data the fixes added.** `counts` and `kernels_advisory` (2 of 2 counted, 4 advisory, apart
  from AGT2-8), `doi`/`doi_url`, and `model_reviews` (`agree: false`, with "says" in
  non-verdict words) are clear in the records and the skill.
- **Latency** (debug build, 10 listed theorems). Median and maximum:

  | Call | Median | Maximum | Size |
  | --- | --- | --- | --- |
  | `find_statement` | 30 ms | 185 ms | |
  | `search_theorems` | 36 ms | 182 ms | |
  | `get_theorem` | 114 ms | 181 ms | 10 kB |
  | `get_verification` | 125 ms | 166 ms | 69 kB over MCP (structured plus a text copy); issue #7 covers field selection |
  | REST reads | 2 to 174 ms | | |
  | `tools/list` | 28 ms | | 68 kB (round 1: 22 kB), mostly output schemas |

## Where MCP lags REST and the site

| Gap | Tracked |
| --- | --- |
| A running run's steps and logs | No (AGT2-5) |
| A project build | #32 |
| The status | #32 |
| One source (`/api/v1/sources/{id}`) | No; `list_sources` covers it |
| DOI lookup (`/doi/{doi}`) | No; doi.org resolves it |
| Witness runs (POST) | REST only, for operators |

## Not checked

- A GitHub repository run end to end: the v4.36.0 repositories at hand need Mathlib, and the brief
  forbids downloading it.
- Real PISA, rate limits (round 1 checked them), a real MCP client, the Kubernetes executor,
  DataCite and the review service (their rows were inserted).

## Commands and results

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse origin/integration` | `bcc6ea0`, before and after |
| `cargo build --locked -p qed-web -p qed-worker` (shared target) | 6 min 3 s, waited on the lock |
| `initdb`; `pg_ctl start` (socket only, port 55489); `qed-worker migrate` | migrated |
| `qed-worker submit-project --local` ×3; `update … visibility='private'` | enqueued 1 ×3; UPDATE 1, UPDATE 1 |
| pair candidates and jobs by SQL; `qed-worker drain` | 5 pass |
| job for `rechk`, `QED_ENVIRONMENTS=envs-broken qed-worker drain` | `fail`, seq 6; both theorems `failed` |
| `qed-worker sign-head`; `qed-worker verify-log` | "6 entries; every link and every stored attestation checks; … signature valid, in the chain: true" |
| v4.33.1 pair and second disproof; `drain` ×2; `verify-log` | pass, seq 7 and 8; "8 entries; every link … checks", head seq 8 signature valid |
| qed-web with `QED_LOG_KEYS=ed25519:…:hex` | exits "Odd number of digits": key ids contain `:`, so `split_once(':')` cuts the id (outside this lens; started without it, keys come from `signing_keys`) |
| MCP `initialize` | `2026.12.22341+bcc6ea0` |
| `fs.py`, `fs2.py`, `fs3.py`, `fs4.py` (find_statement, 40 inputs) | AGT2-1, AGT2-6, AGT2-9 |
| `ws.py` (24 word searches, MCP and REST) | AGT-2 fixed |
| `sub.py` and resubmission | AGT-3 and AGT-5 fixed; AGT2-7 |
| `/log` commands verbatim | Signature Verified Successfully; every entry hash matches |
| `chain.py` (MCP only) | chain ok, head matches, attestation hashes match |
| `rest_sweep.py`; `validate.py` | 30 operation/status pairs fit; all 17 tools fit, answers and errors; AGT2-11 |
| `args.py` (44 argument cases) | every bad argument refused with `bad_request` |
| `sweep.py` (privacy) | no leak |
| running run simulated by SQL; site, MCP and REST reads | AGT2-5 |
| cleanup: `pkill qed-web`, `pg_ctl stop`, `rm -rf /tmp/agt2` (database, blobs, work root, hard links) | done |

not clean
