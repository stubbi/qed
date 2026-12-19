-- Checks of submitted exports (docs/decisions/0056-check-submitted-declarations.md, Work 6;
-- docs/verification.md, "Checks of submitted exports"). Additive: three new tables, a trigger, and
-- `export` added to the kinds of `runs` and `verifications`. Nothing writes a row here while
-- `QED_EXPORT_CHECKS` names no environment, which is the default.

-- What the owner set for an account: its cap on checks in flight (4 without a row) and its monthly
-- kernel-CPU budget for `kernel_time: "batch"` (0 without a row). The owner sets them with
-- `qed-worker export-check-limits`; no other path writes them.
create table export_check_accounts (
    account_id          uuid primary key references identities(id),
    in_flight_cap       integer not null default 4 check (in_flight_cap between 0 and 10000),
    kernel_budget_secs  bigint not null default 0 check (kernel_budget_secs >= 0),
    updated_at          timestamptz not null default now()
);

-- What an account's opt-in attempts hold and spent in one UTC month (`month`, its first day). An
-- attempt with the opt-in adds its reservation to `reserved_secs` when it starts, only while the
-- budget holds it; when it ends, the reservation leaves `reserved_secs` and what its kernels used
-- past 30 s each joins `charged_secs` (`export_check::budget`).
create table export_check_budgets (
    account_id     uuid not null references identities(id),
    month          date not null check (extract(day from month) = 1),
    reserved_secs  bigint not null default 0 check (reserved_secs >= 0),
    charged_secs   bigint not null default 0 check (charged_secs >= 0),
    primary key (account_id, month)
);

-- One request of the kind `export` and its check. `queued` waits over the account's cap until
-- `deadline`, which moves on while one of the account's checks in flight waits for room in the
-- cluster; `started` is in flight, with its job; `ended` says how in `outcome`. A request that the
-- site refused at intake has no row. `request` is `export_check::Request` as the intake gave it,
-- with `visibility` private: every check is private until ADR 0056's Work 9. `export_sha256` and
-- `source_sha256` repeat its digests for lookups.
create table export_checks (
    id               uuid primary key default gen_random_uuid(),
    owner_id         uuid not null references identities(id),
    candidate_id     uuid references candidates(id),
    environment_id   text not null references environments(id),
    request          jsonb not null check (jsonb_typeof(request) = 'object'),
    export_sha256    text not null check (export_sha256 ~ '^[0-9a-f]{64}$'),
    source_sha256    text check (source_sha256 ~ '^[0-9a-f]{64}$'),
    via              text not null check (via in ('rest', 'batch', 'mcp', 'cli')),
    kernel_time      text not null check (kernel_time in ('check', 'batch')),
    visibility       text not null check (visibility in ('public', 'private')),
    state            text not null check (state in ('queued', 'started', 'ended')),
    -- Where the kernels run now: the lane, or the batch path (one-shot step pods).
    path             text check (path in ('lane', 'batch')),
    deadline         timestamptz,
    job_id           uuid references jobs(id),
    run_id           uuid references runs(id),
    -- How many attempts started (at most 2), and the reservation the current one holds.
    attempts         integer not null default 0 check (attempts between 0 and 2),
    reserved_secs    bigint not null default 0 check (reserved_secs >= 0),
    reserved_month   date,
    charged_secs     bigint not null default 0 check (charged_secs >= 0),
    -- When the counted kernels and the trusted analysis were done, before the seal.
    counted_at       timestamptz,
    outcome          text check (outcome in ('pass', 'fail', 'fault', 'refused', 'in_flight_cap',
                                             'reused')),
    code             text,
    reason           text,
    next_step        text,
    detail           jsonb,
    verification_id  uuid references verifications(id),
    created_at       timestamptz not null default now(),
    started_at       timestamptz,
    ended_at         timestamptz,
    updated_at       timestamptz not null default now(),
    check ((state = 'queued') = (deadline is not null and job_id is null)),
    check ((state = 'ended') = (outcome is not null and ended_at is not null)),
    check (state <> 'started' or job_id is not null),
    check ((reserved_secs = 0) = (reserved_month is null))
);
-- The cap counts an account's checks in flight that try the lane; a batch item is never held by
-- it, and its rank among the account's batch items reads the second index. The queue promotes its
-- oldest queued check. The metrics and the end of lost checks read the started ones by job.
create index export_checks_in_flight on export_checks (owner_id)
    where state = 'started' and via <> 'batch';
create index export_checks_batch_started on export_checks (owner_id)
    where state = 'started' and via = 'batch';
create index export_checks_started on export_checks (job_id) where state = 'started';
create index export_checks_queued on export_checks (owner_id, created_at) where state = 'queued';
create index export_checks_deadline on export_checks (deadline) where state = 'queued';
create index export_checks_job on export_checks (job_id) where job_id is not null;
-- The advisory kernels' backlog: the oldest check with a counted result and no seal.
create index export_checks_counted on export_checks (counted_at)
    where state = 'started' and counted_at is not null;

-- The site makes a request's row and its job in one transaction (`db::export_checks::create`).
grant insert on export_checks to qed_web_access;

-- A check's state changed: the site's listener wakes the event stream of that check. The payload
-- is the check's id, never anything of the request.
create or replace function export_checks_notify() returns trigger
    language plpgsql as $$
begin
    perform pg_notify('qed_export_check', new.id::text);
    return null;
end
$$;

drop trigger if exists export_checks_notify on export_checks;
create trigger export_checks_notify
    after insert or update of state, path, counted_at on export_checks
    for each row
    execute function export_checks_notify();

-- A queued check job wakes the claims of the workers that serve this path at once; their poll
-- every 2 seconds stays as the fallback.
create or replace function jobs_notify_export_check() returns trigger
    language plpgsql as $$
begin
    perform pg_notify('qed_export_check_job', new.id::text);
    return null;
end
$$;

drop trigger if exists jobs_notify_export_check on jobs;
create trigger jobs_notify_export_check
    after insert or update of state, run_after on jobs
    for each row
    when (new.kind = 'export_check' and new.state = 'queued')
    execute function jobs_notify_export_check();

-- The run and the sealed verification of a check are of the kind `export`.
alter table runs drop constraint runs_kind_check;
alter table runs add constraint runs_kind_check
    check (kind in ('pair', 'project', 'export')) not valid;
alter table verifications drop constraint verifications_kind_check;
alter table verifications add constraint verifications_kind_check
    check (kind in ('pair', 'project', 'export')) not valid;
