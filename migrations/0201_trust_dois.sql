-- DOIs for verification records (ADR 0002, docs/dois.md). Additive: one new table.
-- Written only by qed-doi. No foreign keys: a DOI outlives its entry's rows, and this table
-- never constrains or writes the tables that hold verdicts.

create table dois (
    id                uuid primary key,
    doi               text not null unique check (doi = lower(doi)),
    entry_kind        text not null check (entry_kind in ('theorem', 'project_version')),
    entry_id          uuid not null,                  -- theorems.id or projects.id
    subject           text not null,                  -- the statement's SHA-256, or the commit
    state             text not null default 'reserved' check (state in ('reserved', 'registered', 'failed')),
    attempts          int not null default 0 check (attempts >= 0),
    next_attempt_at   timestamptz not null,
    lease_expires_at  timestamptz,
    last_error        text,                           -- 'code: message' of the last failed attempt
    reserved_at       timestamptz not null,
    registered_at     timestamptz,
    updated_at        timestamptz not null,
    unique (entry_kind, entry_id, subject),
    check ((state = 'registered') = (registered_at is not null))
);
create index dois_due on dois (next_attempt_at, reserved_at) where state = 'reserved';
create index dois_entry on dois (entry_kind, entry_id);
