-- Indexes the site's read queries need. Additive only: no table, column or row is changed.

-- Theorem pages: dependents ("used by") look for declarations whose uses contain a name.
create index if not exists web_declarations_uses on declarations using gin (uses);
-- Earlier runs of a theorem, and related statements in the same module.
create index if not exists web_declarations_name on declarations (name);
create index if not exists web_declarations_module on declarations (module);
-- Field portals and listed-only lists.
create index if not exists web_theorems_fields on theorems using gin (fields);
create index if not exists web_theorems_status_last on theorems (status, last_verified_at desc);
-- Submission status pages and the runs of a build.
create index if not exists web_verifications_candidate on verifications (candidate_id);
create index if not exists web_verifications_build on verifications (build_id);
create index if not exists web_verifications_finished on verifications (finished_at desc);
-- The status page counts candidates by state per source.
create index if not exists web_candidates_source_state on candidates (source_id, state);
