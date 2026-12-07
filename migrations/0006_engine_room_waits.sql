-- A job whose run the cluster had no room for goes back to the queue without using an attempt
-- (docs/verification.md, "Waiting for room").
--
-- waiting_since: the first refusal since a run of the job last placed a step or ended. A job that
-- has waited longer than the worker's limit ends with the reason.
-- room_waits: refusals in that wait, for the backoff.
alter table jobs add column waiting_since timestamptz,
                 add column room_waits int not null default 0;

-- The worker counts running verify jobs on every claim, and the metrics read the waiting ones.
create index jobs_running_kind on jobs (kind) where state = 'running';
create index jobs_waiting_for_room on jobs (waiting_since) where state = 'queued' and waiting_since is not null;
