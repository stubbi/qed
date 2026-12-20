# DOIs

Every verified entry gets one DOI ([ADR 0002](decisions/0002-dois.md)). The crate `qed-doi` mints
and registers them; the worker calls it, and the site resolves them. This page says how.

## The repository

| | |
| --- | --- |
| DataCite repository | `QAPM.QED`, under Aqora Quantum SAS's membership `QAPM` |
| Prefix | `10.82995` |
| Allowed domains | `qedsquare.com` |
| Password | 1Password item `qed-datacite` in vault `ScienceHub` (created by the owner), fields `repository-id` and `password` |
| API | `https://api.datacite.org`; development uses `https://api.test.datacite.org` |

The server holds the repository password and nothing else of the membership.

## What a DOI looks like and names

`10.82995/qed.2612.k7q2m`: the namespace `qed`, the year and month of minting, and five characters
of Crockford base 32 (`0-9a-z` without `i`, `l`, `o`, `u`) drawn from the operating system's random
source. That gives 33,554,432 suffixes a month. The suffix never names the entry, because names
change and a DOI does not. Every DOI resolves to `https://qedsquare.com/doi/{doi}`, which redirects to the theorem address, such as `https://qedsquare.com/stubbi/qed-examples/Nat.add_comm` (ADR 0059).

A DOI names QED's verification record of one entry:

| Entry | `entry_id` | `subject` | One DOI per |
| --- | --- | --- | --- |
| `theorem` | `theorems.id` | `theorems.statement_sha256` | theorem and statement |
| `project_version` | `projects.id` | the full commit hash | project and commit |

A re-check of the same subject keeps the DOI. A changed statement is a new subject and gets a new
DOI. Only `verified` and `conditional` entries get one: `DoiService::reserve` and
`datacite_attributes` refuse `failed`, `pending` and `incomplete` with code `not_verified`. A
`conditional` entry's metadata names its axioms beyond the standard three (owner decision of
2 Dec 2026).

## The metadata

`datacite_attributes` builds what DataCite receives. `crates/qed-doi/tests/metadata.rs` holds the
full record of a Mathlib theorem and checks every value against DataCite Metadata Schema 4.

| Property | Value |
| --- | --- |
| `creators` | QED (`Organizational`). For a formalization QED made itself, also its agent and model, such as `qed-formalizer (claude-opus-5-5)` |
| `publisher` | QED |
| `titles` | `QED verification of Nat.exists_infinite_primes in Mathlib`, or `QED verification of Mathlib at fc4f59e577fe` |
| `types` | `Dataset`, `Lean 4 verification record` |
| `publicationYear`, `dates` | the year and day of the first passing verification (`Issued`) |
| `version` | the commit, for a project version |
| `descriptions` | `Abstract`: what QED checked, the date, extra axioms of a conditional entry, and that QED checked the Lean statement and nothing about its informal meaning. `TechnicalInfo`: the Lean statement |
| `subjects` | the entry's field ids |
| `rightsList` | CC0 1.0 (`CC0-1.0`, SPDX) for QED's record metadata. The record describes a verification; the work keeps its own licence, which its repository at the commit states |
| `relatedIdentifiers` | the source at the commit (`URL`, `IsDerivedFrom`); papers (`DOI`, `IsSupplementTo`; arXiv papers as `10.48550/arXiv.<id>`); other works (`References`); for a theorem, its project version's DOI (`IsPartOf`) |
| `relatedItems` | the work at the commit with its authors as the source names them (`Software`, `IsDerivedFrom`) |

The work's authors are never creators of QED's record. A paper or reference whose identifier is
not valid is left out and reported in `Mapped::skipped`; it does not hold up the DOI.

## From reserved to registered

1. When a verification passes and an entry is `verified` or `conditional`, the worker calls
   `DoiService::reserve`. It writes a row in `dois` with state `reserved` and a fresh suffix, or
   returns the row the entry already has. A suffix that another entry holds is drawn again; this
   happens before anything reaches DataCite.
2. A job calls `DoiService::register_due` every minute. It claims up to `QED_DOI_BATCH_SIZE`
   reserved rows that are due (`for update skip locked`, with a ten-minute lease), reads each
   entry through the worker's `EntrySource`, and sends `PUT /dois/{doi}` with `event: publish`.
3. The answer decides the row's state:

| Answer | Row | Next |
| --- | --- | --- |
| 201 or 200 | `registered`, `registered_at` set | Nothing; the DOI is permanent |
| No answer, timeout, 5xx | stays `reserved`, `attempts` + 1, due after 1 min, 2 min, 4 min, up to 6 h | The next batch sends the same PUT. DataCite creates the DOI when the name is free and replaces its metadata when it exists, so a lost answer gives one DOI |
| 400, 404, 409, 422 | `failed`, DataCite's reasons in `last_error` | Fix the metadata; `reserve` queues the same DOI again |
| 429 | stays `reserved`, no attempt counted | The batch stops; the rest wait for `Retry-After` (60 s without one) |
| 401, 403 | unchanged | The batch stops and returns `datacite_unauthorized`; check the password |
| Entry no longer verified, or gone | `failed` (`not_verified`, `entry_missing`) | Nothing is sent. A later `reserve` queues the same DOI |

After `QED_DOI_MAX_ATTEMPTS` attempts without an answer the row is `failed`. No path mints a second
suffix for an entry that has a row. A failed row keeps its suffix, because DataCite may hold it.

Every error has a code, a message and a next step (`DoiError::body`), the same shape the API and MCP
use.

## The table

`migrations/0201_trust_dois.sql` adds one table, written only by `qed-doi`.

| Column | Meaning |
| --- | --- |
| `doi` | lower case, unique |
| `entry_kind`, `entry_id`, `subject` | the entry, unique together |
| `state` | `reserved`, `registered` or `failed` |
| `attempts`, `next_attempt_at`, `lease_expires_at`, `last_error` | the retry policy and its record |
| `reserved_at`, `registered_at`, `updated_at` | when |

It has no foreign keys. A DOI outlives the rows of its entry, and the table never constrains or
writes the tables that hold verdicts. `crates/qed-doi/tests/schema.rs` fails if the migration gains
a foreign key, a trigger or a write to another table, or if the crate's SQL names another table.

## Wiring it in

### The worker

Built in `crates/qed-worker/src/trust.rs`, run by `qed-worker serve`:

- At start-up: `DoiSettings::from_lookup(|k| std::env::var(k).ok())`. `None` means DOIs are off and
  nothing below runs. Otherwise `DataCite::new(settings.datacite)`, `PgDoiStore::new(pool)` and
  `DoiService::new(store, registrar, settings.service)`.
- Every minute, a sweep reserves a DOI for up to 1,000 public `verified` or `conditional`
  theorems without a `dois` row (`EntryRef { kind: Theorem, id: theorems.id, subject:
  statement_sha256 }`) and up to 1,000 public project versions with a passing run whose counted
  kernels meet the listing rule (step 6 below; `EntryRef { kind: ProjectVersion, id: projects.id,
  subject: commit }`). `reserve` is idempotent, so the sweep also covers entries verified while
  DOIs were off.
- Then `register_due(&registry, now)`. `Registry` implements `EntrySource` from `theorems`,
  `declarations`, `projects`, `builds` and `candidates`; a private or missing entry reads as
  `Ok(None)`. Papers and authors are not recorded yet, so records carry none.
- Not built: reserving in the transaction that records a run (the sweep stands in), metrics and
  alerts: DOIs registered, retrying and failed per batch (`BatchReport`), the age of the oldest
  `reserved` row, any `failed` row, a batch that returned `datacite_unauthorized`. The batches log
  their counts.

### The site, the API and MCP

- `GET /doi/{doi}` (`crates/qed-web/src/pages/doi.rs`) looks the DOI up with `PgDoiStore::by_doi`
  and answers 302 to the theorem page or the build page of a project version. A reserved row
  redirects too, because DataCite may already resolve it. An unknown or private entry is a 404
  with code `not_found`.
- Theorem pages, their API records and `get_theorem` carry `doi` and `doi_url` once the row is
  `registered`: in the rail, in BibTeX, as the JSON-LD `identifier` and as Dublin Core
  `DC.identifier`. Pages carry no `citation_*` tags (ADR 0002). Project pages do not show their
  DOI yet.
- A registered DOI keeps its page even when its source disappears (ADR 0002). Not built yet: the
  notice page for an entry whose source is gone.

### The cluster (`stubbi/cloud`)

- Egress from the worker to `api.datacite.org` on 443. Staging, if any, needs
  `api.test.datacite.org`.
- The 1Password item `qed-datacite` mapped to `QED_DATACITE_REPOSITORY_ID` and
  `QED_DATACITE_PASSWORD` for the worker only. The site needs no DataCite secret.

## Configuration

| Variable | Default | Meaning |
| --- | --- | --- |
| `QED_DOI_ENABLED` | `false` | Off until set to `true` |
| `QED_DATACITE_ENDPOINT` | `https://api.test.datacite.org` | Set `https://api.datacite.org` in production |
| `QED_DATACITE_REPOSITORY_ID` | none | `QAPM.QED` |
| `QED_DATACITE_PASSWORD` | none | From `qed-datacite` |
| `QED_DOI_PREFIX` | none | `10.82995` |
| `QED_BASE_URL` | `https://qedsquare.com` | DOIs resolve to `{origin}/doi/{doi}` |
| `QED_DOI_BATCH_SIZE` | `100` | DOIs per batch |
| `QED_DOI_MAX_ATTEMPTS` | `8` | Attempts without an answer before `failed` |
| `QED_DOI_TIMEOUT_SECS` | `30` | Per request; connecting has 10 s |

## Volume

Mathlib alone has 193,558 theorem and lemma declarations ([sources.md](sources.md)). Turning DOIs
on registers about that many in the first days, and every Lean release adds the new and changed
statements. ADR 0002 asks Aqora to tell DataCite the volume before QED registers more than 100,000
a year, so that notice is a step of the checklist below.

At 200,000 DOIs in one month, a new draw hits a taken suffix with probability 0.6%, and `reserve`
draws again. Sixteen taken draws in a row end in `suffix_space_crowded`.

## Turning DOIs on

Production minting is off by default: `QED_DOI_ENABLED` is `false`, and the endpoint defaults to
DataCite's test system. Each step is done and recorded before the next.

1. The owner creates the 1Password item `qed-datacite` with the repository id `QAPM.QED` and its
   password.
2. The worker wiring and the site's `/doi/{doi}` route are merged and deployed with DOIs off.
3. `stubbi/cloud` gives the worker egress to `api.datacite.org` and maps `qed-datacite` to its
   environment, still with `QED_DOI_ENABLED=false`.
4. One registration against DataCite's test system. That system has its own accounts, so this
   step needs a test repository there; the production password does not work on it. Check that
   the DOI's metadata reads as intended and that `{origin}/doi/{doi}` redirects to the record.
5. Aqora tells DataCite the expected volume (Mathlib alone about 194,000 theorem declarations)
   before production minting is switched on.
6. Project-version DOIs check the same listing rule as theorems (stubbi/qed#158). Implemented ahead
   of steps 4-5. A project version is due a DOI only from a passing run whose counted kernels meet
   the listing rule, so that a declaration with only the standard axioms would list from it as
   verified. A run fails it when it took its library as given with no basis QED accepts
   (ADR 0021, ADR 0048, ADR 0058), when it is a private research dependency trial, or when its
   kernels are too few or of one family. The worker stores that judgement in
   `verifications.kernels_meet_listing_rule` when it records the run, from the same counted kernels
   that judge the run's declarations. A run recorded before that column existed has none and gets
   no project-version DOI. A DOI is permanent, so such a version waits for a new run. The tests are
   `a_project_version_is_due_a_doi_only_from_a_run_that_lists` and
   `the_version_sweep_does_not_grow_with_builds_that_list_nothing` in `qed-core`, and
   `reserve_due_mints_project_dois_only_from_runs_that_list` in `qed-worker`.
7. A `stubbi/cloud` pull request sets `QED_DOI_ENABLED=true`,
   `QED_DATACITE_ENDPOINT=https://api.datacite.org` and `QED_DOI_PREFIX=10.82995` for the worker.

## Not verified

- No request has reached DataCite's test or production system from this code. The tests use a
  local HTTP server that answers like the API documentation describes. The first check is a
  registration against `api.test.datacite.org` once `qed-datacite` exists.
- That DataCite accepts `publisher` as an object and `relatedItems` exactly as sent is taken from
  DataCite's XML-to-JSON mapping, not from an answer of the API.
