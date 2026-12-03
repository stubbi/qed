# Schema changes

Newest first. Every migration is additive; `0001_registry.sql` is never edited. Engine migrations
are `00NN_*.sql`, site migrations `01NN_web_*.sql`, trust migrations `02NN_trust_*.sql`. Migrations
of the improvement issues are `3NNk_*.sql`: NN the two-digit issue number, k a sequence digit from 0.

## 3060_theorem_renames.sql (issue 6, 3 Dec 2026)

- `declarations.deprecated` (boolean, false by default), `deprecated_since` and
  `deprecated_replacement` (text): the declaration's `deprecated` attribute as the export step read
  it (docs/verification.md, "Exports"), bounded by `qed_core::deprecation`. Data about the source:
  shown, returned and used to rank search results. It decides no verdict, listing or rename. Rows
  recorded before read as not deprecated.
- `declarations.listing` (text, null or `verified`, `conditional`, `incomplete`, `unchecked`): the
  listing rule's judgement of the declaration in its run, written by `db::record` with the run. A
  version address shows only `verified` and `conditional` declarations. Rows recorded before have
  none, so they have no version address.
- `theorems.status` may be `renamed`: a public passing run whose commit descends from the theorem's
  commit no longer declares the name, and exactly one theorem of that run has its type. Not listed;
  the address answers 301. The check is added `not valid` and validated in the same migration,
  which runs in one transaction, so the scan holds the table's lock; QED has no production rows
  yet. Index `theorems_renamed_run` on the run of each renamed theorem, for the take-back.
- New table `theorem_renames` (`project_id`, `from_name`, `to_name`, `type_sha256`,
  `from_declaration_id`, `to_declaration_id`, `verification_id`, `log_seq`, `recorded_at`; unique
  by project, old name and run): written by `qed_core::db::renames` in the transaction that records
  the run, never edited. `log_seq` is the run's log position, so rows come in the order their
  transactions committed. Indexed by old name with the log position (the latest rename of a name),
  by new name, and by `(log_seq, id)` for the API's list. A row whose run a later failed run took
  back stays and is marked `taken_back` when read.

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
