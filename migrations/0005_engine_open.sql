-- Engine, version 5: a theorem whose own proof is `sorry` is an open statement (crate::listing).
-- Additive: one more value for theorems.status. Described for the site in docs/schema-changes.md.

alter table theorems drop constraint theorems_status_check;
alter table theorems add constraint theorems_status_check
    check (status in ('verified', 'conditional', 'failed', 'pending', 'incomplete', 'unchecked', 'open'));

-- Open statements, newest first, for the Open filter of /explore.
create index theorems_open on theorems (last_verified_at desc, id desc)
    where status = 'open' and visibility = 'public';
