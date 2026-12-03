-- Theorem links that survive renames and deprecations (issue 6, ADR 0106, docs/web.md "Renames and
-- earlier statements"). Additive: four columns, one status value, one table, four indexes. Nothing
-- here writes or changes a verdict or an attestation; renames are derived from recorded runs by the
-- worker, in the transaction that records a run.

-- A declaration's `deprecated` attribute, as the export step read it from the compiled module
-- (docs/verification.md, "Exports"). Metadata about the source: shown, returned and used to rank
-- search results. It decides no verdict, no listing and no rename. Rows recorded before this
-- migration read as not deprecated.
alter table declarations add column deprecated boolean not null default false,
                         add column deprecated_since text,
                         add column deprecated_replacement text,
-- The listing rule's judgement of the declaration when its run passed (qed_core::listing::judge):
-- verified, conditional, incomplete or unchecked; null when the run did not pass, and on rows
-- recorded before this migration. Written once with the row. Earlier statements are shown only
-- when it is verified or conditional.
                         add column listing text
                             check (listing in ('verified', 'conditional', 'incomplete', 'unchecked'));

-- `renamed`: a public passing run of a commit that descends from the commit the theorem rests on no
-- longer declares the name, and exactly one theorem of that run has its type (theorem_renames). The
-- address answers 301 to the new name. Not listed, so it leaves lists, search, feeds, counts and
-- sitemaps like any status that is not listed. The migration runs in one transaction, so the
-- validation scans the table under the lock the `alter table` took; QED has no production rows yet.
-- A later change to this check on a large table belongs in a migration of its own.
alter table theorems drop constraint theorems_status_check;
alter table theorems add constraint theorems_status_check
    check (status in ('verified', 'conditional', 'failed', 'pending', 'incomplete', 'unchecked', 'renamed'))
    not valid;
alter table theorems validate constraint theorems_status_check;
-- A failed re-check takes back the renames of the run it checks: it finds the renamed theorems that
-- rest on that run.
create index theorems_renamed_run on theorems (latest_verification_id) where status = 'renamed';

-- One row per rename the worker found when it recorded a passing public run: the name the project
-- listed before, the name the same type has in that run, the declarations and the run behind both,
-- and the run's log position. Written in the transaction that records the run, never edited. A row
-- stops counting when a later failed run of the same commit in the same environment takes its run
-- back; replaying the recorded runs in log order derives the same rows.
create table theorem_renames (
    id                   uuid primary key default gen_random_uuid(),
    project_id           uuid not null references projects(id),
    from_name            text not null,
    to_name              text not null,
    type_sha256          text not null,
    from_declaration_id  uuid not null references declarations(id),
    to_declaration_id    uuid not null references declarations(id),
    verification_id      uuid not null references verifications(id),
    log_seq              bigint not null references log_entries(seq),
    recorded_at          timestamptz not null default now(),
    unique (project_id, from_name, verification_id)
);
-- Where an old address leads (the latest rename of a name, on every request for it), and what a
-- theorem was called before.
create index theorem_renames_from on theorem_renames (project_id, from_name, log_seq desc);
create index theorem_renames_to on theorem_renames (project_id, to_name);
-- The API's list in log order: rows are visible in that order, because the log's lock is held until
-- the recording transaction commits, so a mirror that pages by it misses none.
create index theorem_renames_seq on theorem_renames (log_seq, id);
