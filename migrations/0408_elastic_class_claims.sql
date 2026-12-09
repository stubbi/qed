-- Each elastic claim considers at most one ready row per eligible class/kind.
-- A combined index also keeps a room of zero from walking the verify backlog,
-- and orders equal-priority, equal-ready-time batches by stable job identity.
-- Keep the existing indexes for the established fixed-class claim path.
create index jobs_ready_class_kind_ordered on jobs (cost_class, kind, priority, run_after, id)
    where state = 'queued';
