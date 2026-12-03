# Schema changes

Newest first. Every migration is additive; `0001_registry.sql` is never edited. Engine migrations
are `00NN_*.sql`, site migrations `01NN_web_*.sql`. Migrations of the improvement issues are
`3NNk_*.sql`: `NN` the issue number, `k` a sequence digit from 0 (issue 8's first is `3080`).

## 3081_statement_constants_fill.sql (issue 8, 3 Dec 2026)

- Copies `axioms` onto the theorems that exist, and builds the indexes and the summary view below.
  It runs apart from 3080 so that 3080's ACCESS EXCLUSIVE lock ends first: the update's row
  locks and the SHARE lock of each index build hold up the worker's writes and never stop a read.
  The update of 25,200 theorems took 2.4 s on a shared machine, so about 25 s for 250,000; the
  index builds took 0.12 s.

## 3080_statement_constants.sql (issue 8, 2 Dec 2026)

Columns and the trigger only, so that the lock of `alter table`, which stops every read of
`theorems`, lasts a moment once granted. Getting it can take longer: `alter table` waits for every
transaction that reads the table, such as a summary refresh (6 s at 600,000 theorems), and every
site read that comes after it waits too and answers 503 at the site's 5 s lock timeout. So the
migration sets `lock_timeout` to 2 s and first locks `theorems`, then `declarations`, the order
in which the site reads them: two waits of 2 s stay under the site's limit, and a reader that holds
`theorems` and asks for `declarations` never finds the migration holding it, so no deadlock. When a
lock does not come, the migration rolls back whole, and the worker tries it again in the same
process after a pause, on a new connection, for up to 15 minutes (`qed_worker::migrate`,
operations.md "A migration waits for its locks"). A test keeps any statement over every row out of
3080, and the lock timeout and the lock order first.

- `declarations.statement_constants` (text[], null when not recorded): the constants of the
  declaration's statement, read by `qed-verify` from the export (`Export::statement_constants`,
  the names `statement_sha256` covers; for a pair with a `def … : Prop` target, the def value's).
  An empty list is recorded and means the statement mentions no constant. `uses` keeps the
  statement's and the proof's constants together.
- `theorems.statement_constants` and `theorems.axioms` (text[]): copies of the latest
  declaration's, kept by the trigger `theorems_copy_declaration` on every insert and every change
  of `latest_declaration_id`, whoever writes it. 3081 copies `axioms` for the theorems that
  exist. Searches read these, so their indexes grow with the theorems, not with the runs.
- Partial GIN indexes on listed, public theorems (built by 3081): `web_theorems_statement_constants`
  (`mentions:`) and `web_theorems_axioms` (`axiom:`); `web_theorems_constants_missing` (listed
  theorems without statement constants, by run) for the re-verification sweep.
- Materialized view `web_statement_constants_stats` (`project_id`, `missing`, made by 3081): listed theorems
  per project without statement constants. Refreshed with the other summary views;
  `mentions_unsearched` reads it.
- Theorems recorded earlier have no statement constants until a run records them or the worker's
  daily `statement_constants` job copies them from a project-run declaration with the same
  statement hash (operations.md).

## 0004_engine_project_identity.sql (engine, 2 Dec 2026)

- `projects.repo_key` (text, unique when set): the repository a project is made from, as
  `github.com/owner/repo` (`qed_core::project::RepoId::key`). The worker and the site find a
  repository's project by this key and never by its slug (ADR 0004). Projects without a repository
  have none.
- Projects made before it are keyed from their GitHub URLs; when two have one repository, the older
  keeps the key.
- New repository projects are named `owner.repo` on GitHub, or the host label, path and 12 hex
  digits of the key's SHA-256 elsewhere, and their `name` is `owner/repo`. Existing slugs do not
  change.

## 0003_engine_listing.sql (engine, 2 Dec 2026)

- `declarations.kernels` (jsonb): for a passing run, each counting kernel step's name mapped to
  `accepted` or `declined` for this declaration. Empty for runs that did not pass.
- `theorems.status` may be `unchecked`: fewer kernels accepted it than the listing rule needs. Not
  listed, like `incomplete`.
- New table `statements` (`statement_sha256` primary key, `type_sha256`, `type_text`,
  `first_seen_at`): one row per distinct statement. Declarations refer to it by
  `statement_sha256`; "where else is this stated" is a lookup on `declarations.statement_sha256`.
- Declarations are written in batches of 5,000 rows with `unnest`.

## 0002_engine.sql (engine, 2 Dec 2026)

**New tables**

| Table | What it holds | Writer |
| --- | --- | --- |
| `identities` | People, organisations and agent configurations that own records. Separate from free-text provenance. Nothing writes it yet | site (sign-up, later) |
| `runs` | One run of the verifier: kind (`pair`, `project`), runner, state (`running`, `finished`, `abandoned`), environment, subject SHA-256, owner, visibility, result, the verification it sealed | worker |
| `run_steps` | Every step of a run as it happens: name, kind, command, image, sandbox, times, CPU, peak memory, exit code, signal, verdict, `counts`, reason, log digest and sizes, `truncated`, outputs (JSON) | worker |
| `run_log_chunks` | Live log of a running step; deleted when the step's log is stored | worker |
| `blobs` | Index of content-addressed objects (logs, attestations, exports): SHA-256, size, kind | worker |
| `signing_keys` | Published log signing keys: key id, base64 and PEM public key, retired time | worker |
| `log_head_anchors` | Each signed head's Rekor entry: URL, entry UUID, log index, integrated time, body, inclusion proof | worker |
| `witnesses` | Registered witness keys: key id, display name, URL, public key, `operated_by_qed`, revoked time | site (POST), worker CLI |
| `witness_runs` | Each signed witness submission, the QED verification it was compared with, its result and the agreement (`agree`, `partial`, `disagree`, `different_subject`, `no_qed_run`) with detail | site (POST `/api/v1/witness-runs`) |
| `provenance` | What a source says about a candidate (author, links, toolchain, its own claim), never a verdict | worker (ingest) |
| `catalogue_items` | A source's catalogue: problems, statements, reductions, steps, with parents and titles | worker (ingest) |
| `source_cursors` | How far each adapter has read | worker |

**New columns**

| Table | Columns |
| --- | --- |
| `projects`, `builds`, `candidates`, `verifications`, `theorems` | `visibility` (`public` by default, or `private`); `owner_id` on projects, candidates, verifications |
| `candidates` | `attempts`, `cost_class` (`S`, `M`, `L`, `XL`); state may be `parked` |
| `verifications` | `kind`, `runner` (`qed` or a witness key id), `subject_sha256`, `run_id` |
| `environments` | `kernel_profile`, `reference_sha256`, `profile` (JSON) |
| `declarations` | `statement_sha256` (indexed) |
| `theorems` | `kind` (`declaration`, `pair`), `polarity` (`proof`, `disproof`), `statement_sha256` (indexed); status may be `incomplete` (uses `sorryAx`) |
| `jobs` | `lease_expires_at`, `idempotency_key` (unique when set), `max_attempts`, `finished_at`, `cost_class` |

The worker now also fills `theorems.title` (the first paragraph of the docstring, the author's words)
and `theorems.search`.

**JSON shapes**

- `verifications.attestation`: `qed.attestation/v3`, canonical JSON
  (`crates/qed-core/src/attestation.rs`). Top-level keys: `schema`, `attestation_sha256`, `subject`,
  `environment`, `tools`, `steps`, `evidence`, `claim`, `run`. `claim.kernels` maps each kernel
  step name (`kernel:lean-4.33.1`, `compare:comparator`, …) to its verdict (`ok`, `rejected`,
  `fault`, `skipped`, `not_applicable`). `steps[].counts` says whether the step decided the result.
- `verifications.kernels`: the same map as `claim.kernels`.
- `run_steps.outputs`: per step, for example the kernel's `from`, `version`, `binary_sha256`,
  `input` (`export` or `module`); the export's `sha256`, `bytes`, `declarations`.
- `witness_runs.submission`: `qed.witness-run/v1`: `{schema, witness, subject_sha256, attestation,
  declarations: [{name, kind, type_sha256, statement_sha256, axioms}], submitted_at}`; the
  signature is over `qed-witness-run/v1\n` + SHA-256 of the canonical payload.
- `log_head_anchors.inclusion_proof`: Rekor's own shape, `{logIndex, rootHash, treeSize, hashes: [hex], checkpoint}`.

**For the site**

- A private run is in the log by its hashes only; pages and the API must not show private rows.
- `qed_core::db::lookup::proved(pool, By::Statement | By::Type, sha256, limit)` answers "has this
  been proved already?" from public passing QED runs.
- Live run pages read `runs`, `run_steps` and `run_log_chunks`; finished logs are blobs
  (`sha256/<2>/<hex>`).
