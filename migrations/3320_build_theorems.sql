-- A build's theorems by name (GET /api/v1/projects/{slug}/builds/{commit}, MCP get_build): the
-- listed, public theorems whose status comes from one run, in byte order. A build reads one range
-- of it per run, for its pages and its count. Additive only: no table, column or row is changed.
--
-- The predicate repeats the listed statuses and the visibility literally, as
-- qed_core::read::theorems::by_build and build_count do, so the planner can match it in generic
-- plans too.
create index if not exists web_theorems_run_name
    on theorems (latest_verification_id, (name collate "C"))
    where status in ('verified', 'conditional') and visibility = 'public';
