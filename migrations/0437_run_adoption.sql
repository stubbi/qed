-- A run whose worker stopped can be taken up by the next worker, which adopts the step Jobs it
-- left in the cluster (ADR 0053). Until then the run is `suspended`: it still counts as running for
-- the reaper and the room, and its job names it in `resume_run`. Every change is additive. The
-- checks are added `not valid`, so the migration does not scan a table to check them. The partial
-- indexes are plain builds in the migration's transaction, as in 0419_jobs_running_group.sql: each
-- holds SHARE on its table while it builds, so writes wait for it while reads go on.

alter table runs drop constraint runs_state_check;
alter table runs add constraint runs_state_check
    check (state in ('running', 'suspended', 'finished', 'abandoned')) not valid;
-- When the run was suspended; past `QED_ADOPT_SECS` housekeeping abandons it.
alter table runs add column suspended_at timestamptz;
-- How often the run was taken up again. Each generation numbers its Jobs from its own base, so
-- that no new Job or staged file has the name of one the earlier workers made.
alter table runs add column resumes integer not null default 0;
alter table runs add constraint runs_resumes_check check (resumes >= 0) not valid;
create index runs_suspended on runs (id) where state = 'suspended';

-- The suspended run a queued job takes up when it is claimed.
alter table jobs add column resume_run uuid;
create index jobs_resume on jobs (cost_class, priority, run_after)
    where state = 'queued' and resume_run is not null;

-- A library replay root put back by a stop keeps its run id until `adopt_until`, so that the next
-- claim adopts its Jobs; `resumes` numbers the generations as for runs.
alter table library_replays add column adopt_until timestamptz;
alter table library_replays add column resumes integer not null default 0;
alter table library_replays add constraint library_replays_resumes_check check (resumes >= 0)
    not valid;
create index library_replays_adoptable on library_replays (run_id) where adopt_until is not null;

-- The attempts of a run's steps that ended and whose outputs the worker copied back and checked,
-- by the SHA-256 of the step Job's identity: its pod spec, deadline and the digest of its inputs
-- as staged. A worker that takes up the run uses an entry instead of running the attempt again,
-- after checking the attempt's log and outputs in the staging bucket against the digests here. The
-- run id is a verification run's or a library replay root's; housekeeping deletes the entries of
-- runs that no longer run.
create table run_step_journal (
    run_id          uuid not null,
    identity_sha256 text not null check (identity_sha256 ~ '^[0-9a-f]{64}$'),
    entry           jsonb not null,
    recorded_at     timestamptz not null default now(),
    primary key (run_id, identity_sha256)
);
-- An ordinary table under 0401_access_roles.sql: only the worker writes it, as it writes
-- `run_steps`, and the site may read it.
