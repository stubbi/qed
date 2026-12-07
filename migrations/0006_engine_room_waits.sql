-- A job whose run the cluster had no room for goes back to the queue without using an attempt
-- (docs/verification.md, "Waiting for room").
--
-- waiting_since: the job's first refusal since a run of it last ended any other way, or since it
-- was last put back. Shown to the client.
-- room_waits: refusals since then, for the backoff.
-- room_waited_secs: the time those refusals took, in seconds: each refused step's own wait and
-- each backoff, never the time the job spent queued behind others. A job ends when it reaches the
-- worker's limit.
alter table jobs add column waiting_since timestamptz,
                 add column room_waits int not null default 0,
                 add column room_waited_secs bigint not null default 0;

-- The worker counts running verify jobs on every claim, and the metrics read the waiting ones.
create index jobs_running_kind on jobs (kind) where state = 'running';
create index jobs_waiting_for_room on jobs (waiting_since) where state = 'queued' and waiting_since is not null;
