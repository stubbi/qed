-- A verify job that runs as a member of a pair group (ADR 0046) names its group. A group run
-- holds one volume and counts as one run against the cluster's room, however many members it
-- has. A claim of a job alone clears it.
alter table jobs add column run_group uuid;
create index jobs_running_group on jobs (run_group) where state = 'running' and run_group is not null;
