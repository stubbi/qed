-- Checks a person waits for (ADR 0055, decision 1; docs/verification.md, "Interactive checks").

-- While the room left to batch work is full and room is held for checks, a claim takes a check
-- alone (`jobs::CLAIM_INTERACTIVE`): it reads the few ready interactive verify jobs in claim order,
-- never the batch backlog. A plain build in the migration's transaction, as `jobs_verify_ended`
-- (0438): writes to `jobs` wait for it while reads go on, and it comes before the triggers below.
create index if not exists jobs_interactive_ready on jobs (priority, cost_class, run_after)
    where state = 'queued' and kind = 'verify' and priority < 0;

-- A queued interactive verify job wakes the workers' claims at once. One listener per worker
-- waits on the channel; the claims' poll every 2 seconds stays as the fallback. The payload is the
-- job's id. Only a write that sets the state, the priority or the time a job is due can make a job
-- ready, so a lease's renewal never fires it.
create or replace function jobs_notify_interactive() returns trigger
    language plpgsql as $$
begin
    perform pg_notify('qed_interactive_job', new.id::text);
    return null;
end
$$;

drop trigger if exists jobs_notify_interactive on jobs;
create trigger jobs_notify_interactive
    after insert or update of state, priority, run_after on jobs
    for each row
    when (new.kind = 'verify' and new.state = 'queued' and new.priority < 0)
    execute function jobs_notify_interactive();

-- What a person follows changed: the state of a private candidate (a draft or a course check), of
-- its interactive verify job, or of a step of its private run. The site's one listener per process
-- wakes the event streams of the checks and drafts that read that candidate; each reads its state
-- again with the same query, and the same privacy, as its JSON. The payload is the candidate's id,
-- never anything of the candidate itself.
create or replace function candidates_notify_check() returns trigger
    language plpgsql as $$
begin
    perform pg_notify('qed_check', new.id::text);
    return null;
end
$$;

drop trigger if exists candidates_notify_check on candidates;
create trigger candidates_notify_check
    after update of state on candidates
    for each row
    when (old.state is distinct from new.state and new.visibility = 'private')
    execute function candidates_notify_check();

create or replace function jobs_notify_check() returns trigger
    language plpgsql as $$
begin
    perform pg_notify('qed_check', new.payload->>'candidate');
    return null;
end
$$;

drop trigger if exists jobs_notify_check on jobs;
create trigger jobs_notify_check
    after update of state on jobs
    for each row
    when (new.kind = 'verify' and new.priority < 0 and old.state is distinct from new.state
          and new.payload ? 'candidate')
    execute function jobs_notify_check();

create or replace function run_steps_notify_check() returns trigger
    language plpgsql as $$
declare
    candidate uuid;
begin
    select r.candidate_id into candidate from runs r
     where r.id = new.run_id and r.visibility = 'private';
    if candidate is not null then
        perform pg_notify('qed_check', candidate::text);
    end if;
    return null;
end
$$;

drop trigger if exists run_steps_notify_check on run_steps;
create trigger run_steps_notify_check
    after insert or update of state on run_steps
    for each row
    execute function run_steps_notify_check();
