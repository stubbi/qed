-- A job whose run the cluster had no room for goes back to the queue without using an attempt
-- (docs/verification.md, "Waiting for room").
--
-- waiting_since: when the job last went back to the queue to wait for room. Cleared when it is
-- claimed. Shown to the client.
-- room_waits: refusals since a run of the job last ended any other way, for the backoff.
-- room_waited_secs: the time those refusals took, in seconds: each refused step's own wait and
-- each backoff. Never the time the job spent queued. A job ends if its next backoff would
-- exhaust the worker's wait budget.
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

-- The worker's latest reading of the room, one row per cost class it takes, and the only rows its
-- room loop writes. full_since: since when the quotas have left room for no run of the class, or
-- null while they have room; why: which resources. qed_runs: a QED verify job was running. A
-- reading is current while fresh_until is ahead: a worker that stops reading lets it lapse. The
-- batch status shows a current reading of no room on the ready verify jobs of the class, read at
-- request time; nothing is written to a job.
create table room_readings (
    cost_class  text primary key,
    full_since  timestamptz,
    why         text,
    qed_runs    boolean not null,
    read_at     timestamptz not null,
    fresh_until timestamptz not null
);

-- The worker counts running verify jobs on every claim, and the metrics read the waiting ones.
create index jobs_running_kind on jobs (kind) where state = 'running';
create index jobs_waiting_for_room on jobs (waiting_since) where state = 'queued' and waiting_since is not null;

-- A full room must not scan the verify backlog to find other work. The room loop also reads only
-- active runs, not the history of verification.
create index jobs_ready_without_verify on jobs (cost_class, priority, run_after)
    where state = 'queued' and kind <> 'verify';
create index runs_running on runs (id) where state = 'running';
