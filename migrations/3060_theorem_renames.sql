-- Theorem links that survive renames and deprecations (issue 6, docs/web.md "Renames and earlier
-- statements"). Additive: three columns, one status value, one table. Nothing here writes or
-- changes a verdict or an attestation; renames are derived from recorded runs by the worker.

-- A declaration's `deprecated` attribute, as the export step read it from the compiled module
-- (docs/verification.md, "Exports"). Metadata about the source: shown, returned and used to rank
-- search results, never part of a verdict, a hash or the listing rule. Rows recorded before this
-- migration read as not deprecated.
alter table declarations add column deprecated boolean not null default false,
                         add column deprecated_since text,
                         add column deprecated_replacement text;

-- `renamed`: a newer commit of the project no longer declares the name, and the same type continues
-- under another name (theorem_renames). The address answers 301 to the new name. Not listed, so it
-- leaves lists, search, feeds, counts and sitemaps like any status that is not listed.
alter table theorems drop constraint theorems_status_check;
alter table theorems add constraint theorems_status_check
    check (status in ('verified', 'conditional', 'failed', 'pending', 'incomplete', 'unchecked', 'renamed'));

-- One row per rename the worker found when it recorded a passing run of a newer commit: the name
-- the project declared before, the name the same type has in that run, and the declarations and run
-- behind both. Written in the transaction that records the run, never edited.
create table theorem_renames (
    id                   uuid primary key default gen_random_uuid(),
    project_id           uuid not null references projects(id),
    from_name            text not null,
    to_name              text not null,
    type_sha256          text not null,
    from_declaration_id  uuid not null references declarations(id),
    to_declaration_id    uuid not null references declarations(id),
    verification_id      uuid not null references verifications(id),
    recorded_at          timestamptz not null default now(),
    unique (project_id, from_name, verification_id)
);
-- Where an old address leads (the latest rename of a name, on every request for it), and what a
-- theorem was called before.
create index theorem_renames_from on theorem_renames (project_id, from_name, recorded_at desc);
create index theorem_renames_to on theorem_renames (project_id, to_name);
-- The API's list, oldest first, paged by (recorded_at, id).
create index theorem_renames_recorded on theorem_renames (recorded_at, id);
