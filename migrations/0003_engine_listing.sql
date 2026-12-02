-- Each declaration is judged on its own (docs/verification.md, "Listing"): which counting kernels
-- accepted or declined it, and a status for theorems that fewer kernels accepted than the rule needs.
alter table declarations add column kernels jsonb not null default '{}';

alter table theorems drop constraint theorems_status_check;
alter table theorems add constraint theorems_status_check
    check (status in ('verified', 'conditional', 'failed', 'pending', 'incomplete', 'unchecked'));

-- One row per distinct statement (by statement hash), wherever it occurs: projects and pairs that
-- state the same thing share it. Declarations point at it by `statement_sha256`.
create table statements (
    statement_sha256  text primary key,
    type_sha256       text not null,
    type_text         text not null default '',
    first_seen_at     timestamptz not null default now()
);
create index statements_type on statements (type_sha256);
