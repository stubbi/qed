-- A job whose run the cluster had no room for goes back to the queue without using an attempt
-- (docs/verification.md, "Waiting for room").
--
-- waiting_since: when the job last went back to the queue to wait for room. Cleared when it is
-- claimed. Shown to the client.
-- room_waits: refusals since a run of the job last ended any other way, for the backoff.
-- room_waited_secs: the time those refusals took, in seconds: each refused step's own wait, each
-- backoff, and the time the job was held back by a room of zero while no QED run held it. Never
-- the time it spent queued behind other jobs. A job ends when this reaches the worker's limit.
alter table jobs add column waiting_since timestamptz,
                 add column room_waits int not null default 0,
                 add column room_waited_secs bigint not null default 0;

-- A wait for room ends when the job ends (done, failed) or a run of it ends any other way (a fault
-- queued again, a lease released). Only a wait for room itself moves a job from running back to
-- queued with more room_waits. One rule here, so that no code path that moves a job, such as
-- learn's retry of a faulted draft from its end, can find an old wait.
create function jobs_room_wait_ends() returns trigger language plpgsql as $$
begin
    if new.state in ('done', 'failed')
       or (old.state = 'running' and new.state = 'queued' and new.room_waits <= old.room_waits) then
        new.waiting_since := null;
        new.room_waits := 0;
        new.room_waited_secs := 0;
    end if;
    return new;
end
$$;

create trigger jobs_room_wait_ends before update of state on jobs
    for each row when (old.state is distinct from new.state)
    execute function jobs_room_wait_ends();

-- When the quotas leave room for no run, no verify job is claimed: the ready ones of `classes` are
-- held back. Only the worker's room loop writes here: each reading of zero extends the current
-- hold or starts one, and a reading with room ends it. A hold is current while fresh_until is
-- ahead; a worker that stops measuring lets it lapse, so a gap counts for no job. `outside`: no
-- QED verify job ran, so something else held the room, and the time counts toward the wait of
-- each job the hold kept back (its overlap with the time the job was ready in the queue).
create table room_holds (
    id          bigserial primary key,
    since       timestamptz not null,
    seen_at     timestamptz not null,
    fresh_until timestamptz not null,
    outside     boolean not null,
    classes     text[] not null,
    why         text not null
);
create index room_holds_seen on room_holds (seen_at);

-- The worker counts running verify jobs on every claim, and the metrics read the waiting ones.
create index jobs_running_kind on jobs (kind) where state = 'running';
create index jobs_waiting_for_room on jobs (waiting_since) where state = 'queued' and waiting_since is not null;
