# Round 1, lens: the experience of agents (pass 2), stubbi/qed PR #30

Reviewer: fresh agent, 2 Dec 2026. Head under review: `60bb558` (`git fetch origin`: still the head
of `integration`). Verdict: not clean (4 High, 6 Medium, 4 Low).

## Method

- Scratch worktree `/tmp/agt/src` at `60bb558`. Shared target dir. Own Postgres 16 on port 55434.
  qed-web on 127.0.0.1:8454.
- Seeded as `docs/integration.md` "End to end" says:
  - `qed-worker migrate`;
  - `submit-project --local` for the demo project (v4.36.0-core);
  - a renamed copy `hiddenlab` with one extra theorem, `Demo.secret_hidden_lemma`, marked private
    before the drain (candidate and project);
  - the corpus's good pair queued on v4.36.0;
  - `drain` with the local executor (bwrap);
  - `sign-head`, `verify-log`.
- Result of the seed: 3 passing runs; the good pair passes on v4.36.0; 3 log entries; a head signed
  by `ed25519:a7ece67745ebae8a`; verify-log clean. Demo: 5 verified, `Demo.uses_axiom` conditional
  on `Demo.big` (con-leche and con-ron declined), `Demo.todo` incomplete.
- Acted as an agent with only the skill, `/mcp` and `/api/v1`. Every call was recorded with its
  status, latency, size and answer: `pr30/round1-agents-calls.jsonl` (155 calls of the second seed). Scripts are in
  `pr30/agents-tools/` (`q.py` recorder, `sweep.py` privacy sweep, `validate.py` schema check).
- A first seed was discarded: psql ran my two `update … visibility` statements and a failing
  `select` as one transaction, so the private copy stayed public. I recreated the database and
  seeded again; all results below are from the second seed.
- Scratch, Postgres and qed-web are removed. The worktree is removed with
  `git worktree remove --force`.

## Findings

### AGT-1. High. "Has this been proved already?" by statement never matches anything the engine verified

Where:
- `deploy/lean/qed-export/QedExport.lean.in:40-53`: `describe` prints types with `Meta.ppExpr` and
  `pp.fullNames`. These are the types stored in `declarations.type_text`.
- `crates/qed-core/src/read/search.rs:450-560` (`find_statement`): compares shapes of that text.
- MCP `find_statement`; `GET`/`POST /api/v1/statements/find`.

What is wrong:
- The engine stores types without Lean's notation. `Demo.add_comm'` is stored as
  `∀ (a b : Nat), Eq (instHAdd.hAdd a b) (instHAdd.hAdd b a)`, and `Demo.uses_axiom` as
  `Exists fun n => GT.gt n 5`.
- A statement an agent writes (`a + b = b + a`) never has the same shape as that text, so the text
  path ("Probably") never fires.
- `similar` stays empty, because `theorems.search` holds no statement words (see AGT-2).
- Only hashes match, and an agent cannot compute `statement_sha256` or `type_sha256` without QED's
  exporter.
- The same text is the `statement` field in every API and MCP item, in markdown resources and on
  pages. It is not valid Lean source: `instHAdd.hAdd a b` does not elaborate as written.
- `docs/integration.md` says `find_statement` answers "Yes", but that was checked with a hash only.
- UX-25 (Low, follow-up list) mentions "the stored type" in resources. It does not cover this
  effect.

Evidence (MCP `find_statement`, `limit: 3`, against the e2e data):

| Input | `answer` | `exact` |
| --- | --- | --- |
| `theorem Demo.add_comm' (a b : Nat) : a + b = b + a` (the exact source) | "No match. …" | [] |
| `(a b : Nat) : a + b = b + a` | "No match. …" | [] |
| `theorem foo   (x y : ℕ) :\n    x + y = y + x` | "No match. …" | [] |
| `∀ a b : Nat, a + b = b + a` | "No match. …" | [] |
| `theorem foo {a b : Nat} : a + b = b + a` | "No match. …" | [] |
| `theorem q : ∃ n : Nat, n > 5` (`Demo.uses_axiom`) | "No match. …" | [] |
| `theorem t (a b : Nat) : a * b = b * a` (near) | "No match. …" | [], similar [] |
| `hello world, is this proved?` | "This does not read as a Lean statement …", `parsed: false` | [] |
| `∀ (a b : Nat), Eq (instHAdd.hAdd a b) (instHAdd.hAdd b a)` (the stored text) | "Probably. …" | `same_statement` |
| `type_sha256` / `statement_sha256` from `get_theorem` | "Yes. …" | `type_sha256` / `statement_sha256` |

REST `GET` and `POST /api/v1/statements/find` with the exact source statement also answer
"No match".

Smallest fix:
- Make `--describe` print with Lean's delaborator and notation (no `pp.fullNames`; builtin
  delaborators enabled), so `type_text` reads like source.
- Add a test that runs `find_statement` with a source statement against a demo project recorded by
  the worker, and expects `same_statement`.
- Until then, the answer text should say that text matching does not cover these records.

### AGT-2. High. Word search on engine data ignores statements and stemmed docstring words

Where:
- `crates/qed-core/src/db/record.rs:395-396`: the engine writes `search` as
  `to_tsvector('simple', <name with dots as spaces>)` plus `to_tsvector('english', <first docstring
  paragraph>)`.
- The web queries `to_tsquery('simple', …)` (`crates/qed-core/src/read/search.rs:232, 245, 536`).
- The web's own contract, `SEARCH_VECTOR_SQL` (`search.rs:85-90`), says what the engine should
  index, all with `simple`:
  - A: the name's words and the name;
  - B: the title;
  - C: the docstring;
  - D: the statement.
- MCP `search_theorems` says it searches "words in names, statements and docstrings"
  (`crates/qed-web/src/mcp.rs:111`).

What is wrong:
- Statement words are never indexed.
- Docstring words match only when their English stem equals the word.
- camelCase names are not split.

Evidence (MCP `search_theorems`, e2e data; the stored `search` column is shown below the table):

| Query | Result | Why it should match |
| --- | --- | --- |
| `commutative` | 0 | Title of `Demo.add_comm'`: "Addition of natural numbers is commutative." |
| `Addition` | 0 | Same title |
| `doubling` | 0 | Title of `Demo.double_add`: "Doubling adds." |

Stored `search` for `Demo.add_comm'`:
`'add':2A 'addit':4B 'comm':3A 'commut':9B 'demo':1A 'natur':6B 'number':7B`.

With AGT-1, both "before proving" steps of the skill fail for statements and for words. Only Lean
names work.

Smallest fix:
- Have `record.rs` write the search vector with `SEARCH_VECTOR_SQL` and `words(name)`, as the seed
  does.
- Add a test: words from a recorded theorem's title and statement find it.

### AGT-3. High. A submitted repository is never verified, and resubmitting cannot retry it

Where:
- `crates/qed-web/src/submit.rs:197-217`: the candidate payload has no `environment`, and no
  provenance row holds a toolchain.
- `crates/qed-worker/src/verify.rs:103-111` (`choose`): falls back to `QED_DEFAULT_ENVIRONMENT`
  only. If that is unset, it skips the candidate.
- `crates/qed-verify/src/pipeline.rs:1805-1810`: when the environment is set but the repository's
  `lean-toolchain` differs, the fetch step faults.
- `submit.rs:181-182`: a resubmission joins the existing candidate in any state and adds no job.
- stubbi/cloud `qed-held` `deploy/apps/qed/worker.yaml` sets no `QED_DEFAULT_ENVIRONMENT`.
  `docs/integration.md` "Changes for stubbi/cloud" does not list it.

What is wrong:
- Task 3 ("submit my repository and tell me when it is verified") ends in `skipped` for every
  repository.
- With a default environment set, every repository on another toolchain faults.
- A later fix cannot help earlier submissions: resubmitting returns `already_submitted: true`,
  state `skipped`, and the false `next` "QED verifies submissions in queue order".
- "What remains" lists pairs only.

Evidence:
- 13 `submit_repository` calls, then `QED_CLASSES=S=0,M=0,L=1,XL=0 qed-worker drain`. Then:
  `select state, reason, count(*) from candidates where source_id='submissions'` returns
  `skipped | no environment here can check it (toolchain None) | 13`.
- `get_submission` then answers:
  `{"finished": true, "state": "skipped", "reason": "no environment here can check it (toolchain None)", "runs": []}`.
- At 21:00:03 UTC I resubmitted the same repository and commit. The answer was
  `{"already_submitted": true, "state": "skipped", "next": "QED verifies submissions in queue order. …"}`,
  and `select count(*) from jobs where state='queued'` returned 0.

Smallest fix:
- Read `lean-toolchain` (and the manifest) at the commit before choosing an environment. Store it
  as provenance `toolchain`, as the ingests do.
- When no environment matches, refuse or skip with a reason that names the toolchain and what to
  do.
- Requeue a `skipped` or `fault` candidate on resubmission.
- Add `QED_DEFAULT_ENVIRONMENT` and the environment files to the cloud changes.

### AGT-4. High. The published check of the signed log head fails for every head the worker signs

Where:
- `crates/qed-web/src/api.rs:916`: `signature_base64` is made by hex-decoding `signature`. The
  engine stores base64, so the field is `""`.
- `crates/qed-web/src/openapi.rs:191`: says `signature` is hex.
- `crates/qed-web/src/pages/log.rs:93-95`: the command uses `.signature_base64`.
- `pages/log.rs:203-207`: `/log/key.pem` concatenates every key, and `openssl` reads only the
  first. In development that is `dev-fixture-1`. In production, after any key rotation, it is the
  oldest key.

What is wrong: Task 5 ("check the evidence") fails with the commands QED publishes. Principle 4
says "Evidence anyone can check". `signature_valid: true` holds only inside QED.

Evidence:
- `/api/v1/log/head` answers:
  `"signature": "PQKsVujm…UAQ=="` (base64), `"signature_base64": ""`, `"signature_valid": true`.
- The `/log` commands, run verbatim, print `Signature Verification Failure`. `head.sig` is 0 bytes.
- `jq -r .signature head.json | base64 -d`, with only the `ed25519:a7ece67745ebae8a` block of
  key.pem, prints `Signature Verified Successfully`.
- The chain walk from the same page passes: "every entry hash matches", no broken link. The
  attestation hash recomputed with `jq -cjS … | sha256sum` matches.

Smallest fix:
- One encoding: serve `signature` as stored and derive the other form correctly.
- Serve the head's own key (`/log/keys/{key_id}.pem`), and have the command fetch it by
  `key_id`.
- Add a test that runs the published commands against a head the worker signed, not a fixture.

### AGT-5. Medium. `queue_position` is always null

Where:
- `crates/qed-core/src/read/submissions.rs:80` matches `payload->>'candidate_id'`. Jobs carry
  `{"candidate": …}` (`submit.rs:213`, `crates/qed-worker/src/sweep.rs:24`).
- Used by MCP `get_submission`, `GET /api/v1/submissions/{id}` and `/submit/{id}`
  (`pages/submit.rs:185`).

What is wrong: the tool says it returns "its place in the queue". The site says "It is number N in
the queue." Neither ever appears.

Evidence:
- Right after `submit_repository`, `get_submission` returned `"state": "queued",
  "queue_position": null`.
- At that time `jobs` held 4 queued rows. This one was the 4th, payload
  `{"via": "mcp", "candidate": "d9c6493c-…"}`.

Smallest fix: `payload->>'candidate'`, with a test that submits and reads the position.

### AGT-6. Medium. The OpenAPI document and docs/api.md disagree with the responses

Where: `crates/qed-web/src/openapi.rs:170-206`, `docs/api.md:38-60, 80-84, 175`. The only test
compares paths (`crates/qed-web/tests/site.rs:432-463`).

Evidence (`validate.py` checked recorded responses against `/api/openapi.json` with jsonschema 4.26):

`GET /api/v1/theorems/{project}/{name}`:
- Error: `kernels: 6 is not of type 'array'`.
- The schema declares `verified_at` and `type`, which are never sent.
- Undeclared fields:
  - `first_verified_at`, `last_verified_at`;
  - `kernel_verdicts`, `kernels_accepted`;
  - `slug`, `api_url`, `title`, `kind`;
  - `doi`, `doi_url`, `model_reviews`;
  - `pair_files`, `credit`, `docstring_is_authors`.
- `kernel_verdicts` uses `declined`, which is not in the `Kernel.verdict` enum.

Other operations:

| Operation | Problem |
| --- | --- |
| `GET /api/v1/log/entries` and `/log/entries/{seq}` | `verification_id: None is not of type 'string'`: private entries are null |
| `GET /api/v1/submissions/{id}` | `finished`, `poll_after_seconds`, `not_listed` undeclared |
| `statements/find` | `parsed`, and the items' `match` and `score`, undeclared |
| `LogHead` | `signature` described as hex, sent as base64 |
| `Error` | `did_you_mean` undeclared |
| `GET /api/v1/statements/find?limit=500` | 200, while the document says the maximum is 50 |

MCP output schemas validate, but leave fields undeclared:
- `get_verification`: `subject`, `environment`, `kernels`, `steps[]` fields, `witnesses`.
- `get_submission`: `reason`, `created_at`, `listed[].status`.
- `get_log_head`: `public_key_url`.

The docs/api.md examples fail:
- `jq '{…, kernels: [.kernels[] | …], verified_at}'` gives `jq: error: Cannot iterate over number (6)`.
- `ID=$(… | jq -r '.items[0].verification')` gives an object, not an id.
- `verification_api_url` does not exist.
- `"match":"statement_text"` does not exist (the matches are `statement_sha256`, `type_sha256`,
  `same_statement`, `similar_statement`).
- docs/mcp.md has the same `statement_text` and a `tools/list` example of 9 tools.

Smallest fix:
- Correct the schemas and the examples.
- Add a test that validates each documented response of a seeded server against its schema.

### AGT-7. Medium. MCP arguments are not checked against the input schemas; wrong types change the answer silently

Where: `crates/qed-web/src/mcp.rs:326-347` (`check_args` checks names only) and `arg()` and
`as_i64` (`mcp.rs:307, 390-395, 441, 449-450`).

Evidence:

| Call | Answer |
| --- | --- |
| `search_theorems {"project": 123}` | `ok`, 6 items, total 6: unfiltered, while the caller asked for a project |
| `search_theorems {"limit": 0}` | `ok`, 1 item |
| `search_theorems {"limit": 500}` | `ok`, clamped to 50 |
| `find_statement {"limit": 500}` | `ok` (clamped) |
| `list_project_theorems {"limit": "5"}` | 6 items (the default 20 applied) |
| `get_step_log {"id": …, "step": "4"}` | "id and step are required." (both were given) |
| `get_theorem {"project": ["x"], …}` | "project and name are required." |

REST refuses `limit=500` with 400 "Use a limit from 1 to 100", so the two interfaces behave
differently.

Smallest fix: validate arguments against each tool's `inputSchema` (type, minimum, maximum, enum)
in `check_args`. Return `bad_request` that names the field and the expected type.

### AGT-8. Medium. MCP cannot do several reads the site and REST do, and no issue tracks the gap

Where: `crates/qed-web/src/mcp.rs:107-297` (12 tools). AGENTS.md principle 5: "Everything the site
does, the API and the MCP server do too". `docs/web-status.md:80` lists only batch reads and field
selection as missing (issue #7).

Missing over MCP, available on the site and over REST:
- projects:
  - the list (`/p`, `/api/v1/projects`);
  - one project (`/p/{slug}`, `/api/v1/projects/{slug}`), with repository, licence and latest
    commit;
  - project builds (`/p/{slug}/b/{commit}`);
- fields (`/f`, `/api/v1/fields`). `search_theorems` takes `field`, and its error points to
  `GET /api/v1/fields`;
- log entries (`/log`, `/api/v1/log/entries{,/seq}`). Task 5's chain walk is impossible over MCP;
- pair files (`/api/v1/verifications/{id}/files/{name}`);
- `/api/v1/status`.

Also false: `list_project_theorems {}` answers "list_sources and search_theorems name projects".
`list_sources` returns no project names, only a `projects` count.

Smallest fix: add `list_projects` / `get_project`, `list_fields` and `get_log_entries`, or open an
issue that tracks them. Correct the hint.

### AGT-9. Medium. A conditional theorem's record contradicts itself about its kernels

Where: `crates/qed-web/src/api.rs:810-814`. `runs[].kernels` uses the run's verdicts. The theorem's
`declarations.kernels` is applied to `kernel_verdicts` only.

Evidence: `get_theorem local-demo-…/Demo.uses_axiom`:
- `kernel_verdicts` has `con-leche: declined` and `con-ron: declined`, and `kernels_accepted` is 4
  of 6.
- In the same answer, `runs[0].kernels` lists all six kernels as `accepted`.

An agent that reads the runs reports 6 of 6 kernels for a theorem that two kernels declined.

Smallest fix: lay `declarations.kernels` over each run's kernels, as `kernel_verdicts` does. Or
label the run's list as run-level.

### AGT-10. Medium. The markdown docs that agents read are stale or false

Where:
- `crates/qed-web/src/pages/docs.rs:290` (`/mcp.md`) lists 8 tools. It leaves out `find_statement`,
  `list_project_theorems`, `get_step_log` and `get_submission`. The HTML `/mcp` is current.
- `/api.md` leaves out `statements/find`, the pair files, `log/entries/{seq}`, `sort`,
  `first_verified_after`, `verified_after` and `witness-runs`.
- `/submit.md` and `/llms.txt` ("Submit: a repository and commit, or a challenge and a solution";
  "MCP: submit_repository, submit_pair") offer pairs, which are refused.
- `docs/mcp.md:123-131`:
  - It says "CI publishes it with `mcp-publisher publish`". No workflow in `.github/workflows/`
    mentions `mcp`.
  - Its command `QED_BASE_URL=https://qed.so qed-web server-json` fails:
    `Error: QED_ENV is production and neither QED_SECRET nor QED_IP_SALT is set`.

`llms.txt` follows `/mcp.md` and `/api.md`, so an agent that starts there misses the tools for
"already proved?", following a submission and reading logs. Earlier AX-3 is fixed for `llms.txt`'s
lead. It still holds for `/mcp.md` and `/api.md`.

Smallest fix:
- Generate `/mcp.md` from `mcp::tools()` and `/api.md` from `openapi::PATHS`.
- Remove the pair wording.
- Make `server-json` not need the secret.
- Correct the CI sentence, or add the job.

### AGT-11. Low. `submit_pair` reports `invalid`, not `not_supported`, and a refused or invalid submission uses the hourly budget

- `crates/qed-web/src/submit.rs:302-308`:
  - the top-level `error.code` is `invalid`;
  - `not_supported` is only in `error.fields[0].code`, attributed to field `challenge`;
  - `next` does not name `submit_repository`.
- `mcp.rs:256` and `docs/mcp.md:40` say the tool refuses "with code not_supported".
- `api.rs:1151` counts before validating. Evidence: 7 invalid calls (bad URL, `http`, host,
  missing owner, missing commit, pair, empty pair) and 13 valid ones, then the 21st call was
  refused: `rate_limited`, "Wait 502 seconds".
- Fix: a top-level `not_supported`. Count only accepted submissions.

### AGT-12. Low. The skill is stale in four places

`skill/qed/SKILL.md`:
- It says `doi` and `model_reviews` are "Planned, not built yet" (lines 79-86, 92-93, 125-126).
  `get_theorem` returns both. With a registered DOI row, `doi` and `doi_url` appear over MCP and
  REST, in the BibTeX and JSON-LD, and `/doi/{doi}` redirects (302). `skill/README.md` says
  planned marks go once the site serves the fields.
- "When a record carries `model_reviews`" (line 84) is always true: every record carries the object
  with `items: []`.
- "Yes" is described only for `match: "type_sha256"` (line 37). `statement_sha256` also answers
  Yes, and the `statement_sha256` input is not mentioned.
- The status table (lines 59-65) leaves out `unchecked`, which the API returns.
- Fix: update SKILL.md.

### AGT-13. Low. Three version strings for one build

- MCP `initialize` `serverInfo.version` and `/server.json` agree: `2026.12.22031+60bb558`. This is
  the right commit.
- `GET /api/v1/version` answers `{"version": "0.1.0", "commit": null, "tag": null}` on the same
  build (`crates/qed-web/src/lib.rs:180-198`).
- `qed-web --version` prints `qed-web 0.1.0 development build`.
- Fix: one version in `BuildInfo`, from `build.rs`.

### AGT-14. Low. Project slugs in REST paths are case-sensitive and have no suggestion

- `GET /api/v1/projects/LOCAL-DEMO-939FC67CF7A9` returns 404 with no `did_you_mean`.
- `?project=` and MCP accept any case (`api.rs:1115-1122` uses `registry::project`, not
  `resolve_project`).
- Earlier AX-5 is fixed elsewhere.
- Fix: use `resolve_project`.

## What holds

- **Privacy.** No private record leaked. Checked:
  - 58 site and REST reads: lists, search, statement find by text and by the private
    `statement_sha256`, sitemaps, feeds, `/data/*.jsonl`, the log, badges, preview images;
  - 15 MCP calls;
  - `resources/list`, `resources/templates/list`, `resources/read`.

  The only matches were 404 messages that echo the requested id. The private log entry shows
  `verification_id: null`, `result: private`. The private theorem's badge is "not verified".
  `/og/p/<private>.png` is byte-identical to the image for an unknown slug. A private DOI returns
  404. A private submission returns `not_found`.
  - Note: `sources` has no visibility, so a source that holds only private projects is listed by
    name. My seed made one (`hiddenlab`). Production private work comes through shared sources.
- **Versions.** `server.json` and `initialize` give the right version. A client that asks for
  2026-07-28 gets 2025-11-25, as docs/mcp.md says.
- **One item shape.** Search, list, find and submission items share one shape. Every tool has an
  `outputSchema`, and no answer violated one.
- **Errors.** Errors carry `code`, `message`, `next`. Over MCP, `next` names the tool and
  `did_you_mean` appears. Unknown arguments and parameters are refused with the list of valid ones.
- **Notes.** Status-dependent notes are correct (earlier AX-8 is fixed).
- **Submissions.** Submission validation is good: bad URL, `http`, other host, missing owner, short
  commit. `listed` and `not_listed` are correct (earlier AX-10 is fixed).
- **Citations.** BibTeX carries "conditional on Demo.big" (earlier UX-5 is fixed).
- **Log chain.** The attestation hash and the chain walk check out.
- **Latency** (debug build, 7 public theorems). Median and maximum per call:

  | Call | Median | Maximum | Size |
  | --- | --- | --- | --- |
  | `find_statement` | 12 ms | 167 ms | |
  | `search_theorems` | 16 ms | 54 ms | |
  | `get_theorem` | 18 ms | 94 ms | 8.3 kB |
  | `get_verification` | 20 ms | 34 ms | 55 kB over MCP (structured content plus a text copy); 26 kB over REST |
  | `get_step_log` | 8 ms | | |
  | REST reads | 2 to 33 ms | | |
  | `tools/list` | | | 21.8 kB |

  These numbers say nothing about scale.

## Earlier findings at this head

| Earlier finding | State at this head |
| --- | --- |
| AX-1 | Wording and `parsed` are fixed. On engine data it fails: AGT-1 |
| AX-2 | `get_submission`, `list_project_theorems` and `get_step_log` exist. Projects, fields and the log are still missing: AGT-8. `queue_position` is broken: AGT-5 |
| AX-3 | Holds for `/mcp.md` and `/api.md`: AGT-10 |
| AX-4 | Not tested; it needs a real PISA |
| AX-5 | Holds for REST project paths only: AGT-14 |
| AX-6, AX-7, AX-8, AX-10 | Fixed |
| AX-9 | In the follow-up list, not raised |
| platform-scan #20 (issue #24) | The build version fixes it |

## Not checked

- Real PISA: `check_lean` and `similar_in_meaning` ran against the fake.
- A real GitHub fetch.
- The v4.33.1 pair.
- The Kubernetes executor.
- DataCite registration: DOI rows were inserted directly, in `registered` and `reserved` states.
- Model reviews with data.
- The witness POST.
- The MCP limit of 300 a minute and the check limit of 10 a minute.
- A real MCP client end to end.

## Commands and results

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse origin/integration` | `60bb558…`, unchanged |
| `cargo build --locked -p qed-web -p qed-worker` (shared target) | finished in 4 min 40 s |
| `initdb`, `pg_ctl start` on port 55434; `qed-worker migrate` | migrations 1, 2, 3, 4, 101 to 105, 201, 202 applied |
| `qed-worker submit-project --local` ×2 | enqueued 1, enqueued 1 |
| `update candidates/projects set visibility='private'` (separate psql calls); pair candidate and job inserted | UPDATE 1, UPDATE 1, INSERT |
| `QED_CLASSES=S=1,… qed-worker drain` | 3 runs recorded as pass (demo, hiddenlab, good pair v4.36.0); head signed at seq 3 |
| `qed-worker sign-head`; `qed-worker verify-log` | "3 entries; every link and every stored attestation checks; … signature valid, in the chain: true" |
| MCP `initialize` (2025-06-18; 2026-07-28) | serverInfo.version `2026.12.22031+60bb558`; protocol 2025-11-25 for the newer request |
| `curl /server.json`; `curl /api/v1/version` | `2026.12.22031+60bb558`; `{"version":"0.1.0","commit":null}` |
| `QED_BASE_URL=https://qed.so qed-web server-json` | fails without `QED_SECRET` |
| MCP `find_statement` ×11 inputs; REST GET and POST `statements/find` | AGT-1 table |
| MCP `search_theorems` and REST `/theorems?q=` | AGT-2 |
| MCP `list_sources`, `list_project_theorems` (pages, cursor, 10 bad inputs), `get_theorem` ×9, `get_verification`, `get_step_log` ×7 | AGT-7, AGT-8, AGT-9 |
| MCP `submit_repository` ×20 and `submit_pair` ×2; REST `POST /submissions` | 21st refused; REST 429 with `Retry-After: 502` and `RateLimit-*` headers; MCP sends no headers |
| `qed-worker drain` with L=1, no default environment | 13 skipped (AGT-3) |
| Resubmission at 21:00:03 UTC | `already_submitted: true`, `skipped`, no job |
| `insert into dois …` (registered, reserved, private, project version); MCP, REST and markdown; `curl /doi/…` | DOI shown; 302 for registered and reserved; 404 for private and unknown |
| `/log` check commands verbatim | `Signature Verification Failure`; chain check passes (AGT-4) |
| `openssl pkeyutl -verify` with `.signature` and the head's key only | `Signature Verified Successfully` |
| `python3 -I sweep.py` | no private data in 76 reads (58 site and REST, 15 MCP tools, 3 resource methods) |
| `python3 -I validate.py` | AGT-6 |
| cleanup: `pg_ctl stop`, `pkill qed-web`, `rm -rf /tmp/agt /var/tmp/agt-work`, `git worktree remove --force /tmp/agt/src` | done |

not clean
