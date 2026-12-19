-- The running pair groups, for the reaper and the room (ADR 0046). A plain build in the
-- migration's transaction: it holds SHARE on `jobs`, so writes wait for it (71 ms with 366,260
-- jobs) while reads go on. `create index concurrently` would not block writes, but it waits for
-- every transaction with an older snapshot, and a second `qed-worker migrate` waiting for the
-- migrator's advisory lock is one: the two deadlock.
create index jobs_running_group on jobs (run_group)
    where state = 'running' and run_group is not null;
