-- The follower claim of a pair group reads this in claim order and stops at the group's size, so
-- its cost does not grow with an account's backlog (ADR 0046). A plain build, as in 0419: writes
-- to `jobs` wait for it (276 to 311 ms with 366,260 jobs, 66,260 of them queued batch pairs).
create index jobs_groupable
    on jobs (group_owner, group_environment, cost_class, priority, run_after, id)
    where state = 'queued' and kind = 'verify' and attempts = 0 and not alone_only
      and group_owner is not null;
