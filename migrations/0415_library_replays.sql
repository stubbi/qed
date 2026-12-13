-- The replay of a library image's own modules, one row per root, and the sets of passing roots
-- that cover an image (docs/decisions/0048-library-environment-replay.md), and the verify jobs
-- held while a replay is pending. Additive: three new tables.
--
-- A root is keyed by the image, the kernels that replay it (`kernels_sha256`: the counted module
-- kernels' binaries, the module check and the profile name), its name and the modules it covers.
-- Running it again with the same key reuses the row: a pass or a fail is final, a fault is tried
-- again a bounded number of times, and a wait for room uses no attempt.
create table library_replays (
    image_sha256            text not null check (image_sha256 ~ '^[0-9a-f]{64}$'),
    kernels_sha256          text not null check (kernels_sha256 ~ '^[0-9a-f]{64}$'),
    root                    text not null check (length(root) between 1 and 1100),
    modules_sha256          text not null check (modules_sha256 ~ '^[0-9a-f]{64}$'),
    environment_id          text not null references environments(id),
    kernel_profile          text not null check (length(kernel_profile) between 1 and 200),
    modules                 text[] not null check (cardinality(modules) between 1 and 20000),
    mode                    text not null check (mode in ('per-module', 'shared')),
    state                   text not null check (state in ('running', 'waiting', 'pass', 'fail', 'fault')),
    attempts                integer not null default 0 check (attempts >= 0),
    -- The executor's run: the step Jobs and the volume are labelled with it, and the reaper keeps
    -- them while the row is running.
    run_id                  uuid not null unique,
    worker                  text check (length(worker) <= 200),
    lease_expires_at        timestamptz,
    run_after               timestamptz not null default now(),
    reason                  text check (length(reason) <= 4000),
    -- The record of the last attempt that ran (`qed.library-replay/v1`), also in the blob store
    -- under its SHA-256, and the one before it when a fault is tried again.
    record_sha256           text check (record_sha256 ~ '^[0-9a-f]{64}$'),
    record                  jsonb,
    previous_record_sha256  text check (previous_record_sha256 ~ '^[0-9a-f]{64}$'),
    started_at              timestamptz not null default now(),
    finished_at             timestamptz,
    updated_at              timestamptz not null default now(),
    primary key (image_sha256, kernels_sha256, root, modules_sha256),
    check ((state in ('pass', 'fail', 'fault'))
           = (record_sha256 is not null and record is not null and finished_at is not null)),
    check ((state = 'running') = (worker is not null and lease_expires_at is not null))
);
create index library_replays_running on library_replays (run_id) where state = 'running';

-- A pass or a fail is a verdict on the root's modules and never changes.
create function library_replays_final() returns trigger language plpgsql as $$
begin
    if old.state in ('pass', 'fail') then
        raise exception 'the library replay of % is final (%)', old.root, old.state;
    end if;
    if tg_op = 'DELETE' then
        return old;
    end if;
    return new;
end $$;
create trigger library_replays_final before update or delete on library_replays
    for each row execute function library_replays_final();

-- Immutable lists of passing roots that together cover every module of an image, with no failed
-- root. A run's attestation names one by its SHA-256 (`library_replay.set_sha256`).
create table library_replay_sets (
    sha256          text primary key check (sha256 ~ '^[0-9a-f]{64}$'),
    image_sha256    text not null check (image_sha256 ~ '^[0-9a-f]{64}$'),
    kernels_sha256  text not null check (kernels_sha256 ~ '^[0-9a-f]{64}$'),
    modules_sha256  text not null check (modules_sha256 ~ '^[0-9a-f]{64}$'),
    environment_id  text not null references environments(id),
    set             jsonb not null,
    created_at      timestamptz not null default now()
);
create index library_replay_sets_key
    on library_replay_sets (image_sha256, kernels_sha256, modules_sha256, created_at, sha256);

-- Verify jobs the worker put back because the library replay of their environment is pending: a
-- run in that image before its replay is sealed names no replay and lists nothing. `until` is the
-- job's `run_after` as the hold set it; the worker makes the job due at once when the replay is
-- sealed or ends without a set, and at start-up when it runs no replay of that environment. A job
-- whose `run_after` changed since is no longer held, and is left alone.
create table library_replay_holds (
    job_id          uuid primary key references jobs(id) on delete cascade,
    environment_id  text not null check (length(environment_id) between 1 and 200),
    until           timestamptz not null,
    held_at         timestamptz not null default now()
);
create index library_replay_holds_environment on library_replay_holds (environment_id);

-- The worker appends sets and never changes them; it does not remove replay rows
-- (0401_access_roles.sql gave it every verb on later tables by default).
revoke update, delete on library_replay_sets from qed_worker_access;
revoke delete on library_replays from qed_worker_access;
