-- A verify job that runs as a member of a pair group (ADR 0046) names its group. A group run
-- holds one volume and counts as one run against the cluster's room, however many members it
-- has. A claim of a job alone clears it.
alter table jobs add column run_group uuid;
create index jobs_running_group on jobs (run_group) where state = 'running' and run_group is not null;

-- The group key of a job that may join a group: the account and the environment of a private
-- statement pair sent in a verification batch, set when the batch is accepted. Null for every
-- other job. The claim of a group's followers reads it through `jobs_groupable` in claim order and
-- stops at the group's size, so its cost does not grow with the account's backlog.
alter table jobs add column group_owner uuid, add column group_environment text;

-- A job that left a group before its verdict (it could not run in the group, or a batch that
-- shared a sandbox gave it no outcome of its own) runs alone from then on and never joins a group
-- again.
alter table jobs add column alone_only boolean not null default false;

update jobs j set group_owner = c.owner_id, group_environment = c.payload->>'environment'
from verification_batch_items i
join candidates c on c.id = i.candidate_id
where i.job_id = j.id and j.state = 'queued' and j.kind = 'verify'
  and c.visibility = 'private' and c.owner_id is not null
  and c.payload->'spec'->>'kind' = 'pair'
  and coalesce(c.payload->'spec'->>'style', 'statement') = 'statement'
  and c.payload->>'environment' is not null;

create index jobs_groupable on jobs (group_owner, group_environment, cost_class, priority, run_after, id)
    where state = 'queued' and kind = 'verify' and attempts = 0 and not alone_only
      and group_owner is not null;
