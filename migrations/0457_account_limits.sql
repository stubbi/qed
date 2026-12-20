-- Limits per account, in the database, where the owner raises them by hand (owner, 19 Dec 2026:
-- "we must be able to set the batch/api limits per user in the database"). Every account is on
-- the plan `default` and gets its values; an override on the account wins over its plan
-- (`qed_core::db::account_limits`). Pricing may add plans later. Additive: three new tables, one
-- partial index on `candidates`, wider checks and comments on `verification_clients`. Described
-- in docs/schema-changes.md; raising a limit is in docs/operations.md.
--
-- `verification_clients` keeps the grant: who may send batches (`enabled`), in which
-- environments, with which credentials. Its three limit columns stay for replicas on the code
-- before this migration during a rollout, and get a copy of each change. Nothing else reads them
-- after it; each client's values are copied into `account_limits` below, so no client's limit
-- changes.
--
-- Locks: Postgres holds every lock until the migration commits, so the one long step comes
-- first, before any other lock is taken. The index on `candidates` is a plain build in the
-- migration's transaction, as in 0419 and 0448: it holds SHARE on `candidates`, so every write to
-- it (a new draft, a batch item, a worker recording a state) waits for the build while reads go
-- on. `select pg_size_pretty(pg_relation_size('candidates'))` before deploying says how much the
-- build reads. The rest takes its locks after the build, on small tables: ACCESS EXCLUSIVE on
-- `verification_clients` for its checks, SHARE ROW EXCLUSIVE on `identities` and `limit_plans`
-- for the new foreign keys; it commits within milliseconds of the build. A lock that is not
-- granted in 5 s fails the migration rather than queueing the site behind it; run it again.
set local lock_timeout = '5s';

-- An account's new drafts in the last hour, counted from their rows on every push.
create index account_limits_native_drafts on candidates (owner_id, created_at)
    where source_id = 'native';


-- What a plan gives an account. Units are in the names. 0 means none: the action is refused.
create table limit_plans (
    name text primary key check (name ~ '^[a-z][a-z0-9_-]{0,39}$'),
    -- Requests to /api/v1 with a QED access token or a verification credential, a minute.
    api_requests_per_minute bigint not null
        check (api_requests_per_minute between 0 and 1000000),
    -- MCP requests with a credential, a minute.
    mcp_requests_per_minute bigint not null
        check (mcp_requests_per_minute between 0 and 1000000),
    -- New native drafts (POST .../drafts, the workspace, push_native_draft), in the last hour.
    drafts_per_hour bigint not null check (drafts_per_hour between 0 and 100000),
    -- Verification batch items accepted in the last hour, for an account with a grant.
    batch_items_per_hour bigint not null
        check (batch_items_per_hour between 0 and 100000000),
    -- Bytes of verification batch bodies accepted in the last hour.
    batch_bytes_per_hour bigint not null
        check (batch_bytes_per_hour between 0 and 1099511627776),
    -- Verification batch items queued or running at once.
    batch_items_in_flight bigint not null
        check (batch_items_in_flight between 0 and 1000000),
    -- Check requests of submitted exports, a minute (ADR 0056, decision 1).
    check_requests_per_minute bigint not null
        check (check_requests_per_minute between 0 and 1000000),
    -- Checks of submitted exports in flight at once (ADR 0056, owner question 7).
    export_checks_in_flight bigint not null
        check (export_checks_in_flight between 0 and 10000),
    -- Kernel-CPU seconds past each counted kernel's first 30 s, a month, for requests that opt
    -- in with `kernel_time: "batch"` (ADR 0056, owner question 6).
    kernel_seconds_past_30s_per_month bigint not null
        check (kernel_seconds_past_30s_per_month between 0 and 1000000000),
    -- Bytes of exports uploaded in the last 24 hours (ADR 0056, Work 7).
    upload_bytes_per_day bigint not null
        check (upload_bytes_per_day between 0 and 1099511627776),
    updated_at timestamptz not null default now()
);

-- Today's values. The batch values are the small default ADR 0017 asks for; every client that
-- has a grant keeps its own values as overrides (below). 1 GiB of uploads a day is 64 exports at
-- ADR 0056's 16 MiB cap, or about 10,000 exports of 100 KiB.
insert into limit_plans (name, api_requests_per_minute, mcp_requests_per_minute, drafts_per_hour,
                         batch_items_per_hour, batch_bytes_per_hour, batch_items_in_flight,
                         check_requests_per_minute, export_checks_in_flight,
                         kernel_seconds_past_30s_per_month, upload_bytes_per_day)
values ('default', 600, 300, 20, 100, 104857600, 10, 600, 4, 0, 1073741824);

-- What the owner set for one account: its plan, and an override per limit (null: the plan's).
-- An account without a row is on `default` with no override.
create table account_limits (
    account_id uuid primary key references identities(id),
    plan text not null default 'default' references limit_plans(name),
    api_requests_per_minute bigint
        check (api_requests_per_minute between 0 and 1000000),
    mcp_requests_per_minute bigint
        check (mcp_requests_per_minute between 0 and 1000000),
    drafts_per_hour bigint check (drafts_per_hour between 0 and 100000),
    batch_items_per_hour bigint
        check (batch_items_per_hour between 0 and 100000000),
    batch_bytes_per_hour bigint
        check (batch_bytes_per_hour between 0 and 1099511627776),
    batch_items_in_flight bigint
        check (batch_items_in_flight between 0 and 1000000),
    check_requests_per_minute bigint
        check (check_requests_per_minute between 0 and 1000000),
    export_checks_in_flight bigint
        check (export_checks_in_flight between 0 and 10000),
    kernel_seconds_past_30s_per_month bigint
        check (kernel_seconds_past_30s_per_month between 0 and 1000000000),
    upload_bytes_per_day bigint
        check (upload_bytes_per_day between 0 and 1099511627776),
    -- Why the owner set it, in the owner's words.
    note text check (length(note) <= 2000),
    updated_at timestamptz not null default now()
);

-- Every change to a plan or to an account's limits: who made it, the row before (null for a new
-- row) and after, and the note. Exactly one of `account_id` and `plan` names what changed.
create table account_limit_changes (
    id bigint generated always as identity primary key,
    account_id uuid references identities(id),
    plan text references limit_plans(name),
    changed_by text not null check (length(changed_by) between 1 and 200),
    old_values jsonb check (jsonb_typeof(old_values) = 'object'),
    new_values jsonb not null check (jsonb_typeof(new_values) = 'object'),
    note text check (length(note) <= 2000),
    changed_at timestamptz not null default now(),
    check ((account_id is null) <> (plan is null))
);
create index account_limit_changes_account on account_limit_changes (account_id, changed_at)
    where account_id is not null;
-- The record of changes only grows: the worker appends to it, and no role changes or removes a row.
revoke update, delete on account_limit_changes from qed_worker_access, qed_web_access;

-- Each verification client keeps its limits: they become the account's overrides.
insert into account_limits (account_id, batch_items_per_hour, batch_bytes_per_hour,
                            batch_items_in_flight, note)
select owner_id, items_per_hour, bytes_per_hour, in_flight,
       'Carried over from verification_clients by migration 0457.'
from verification_clients;
insert into account_limit_changes (account_id, changed_by, old_values, new_values, note)
select l.account_id, 'migration 0457', null, to_jsonb(l) - 'updated_at', l.note
from account_limits l;

-- The limits are read from `account_limits` only. The columns stay, with the bounds
-- `account_limits` has, until a later migration drops them; every change to an account's or a
-- plan's limits copies the batch limits in force into them (`account_limits::mirror_clients`).
alter table verification_clients
    drop constraint verification_clients_items_per_hour_check,
    drop constraint verification_clients_in_flight_check,
    drop constraint verification_clients_bytes_per_hour_check,
    add constraint verification_clients_items_per_hour_check
        check (items_per_hour between 0 and 100000000),
    add constraint verification_clients_in_flight_check
        check (in_flight between 0 and 1000000),
    add constraint verification_clients_bytes_per_hour_check
        check (bytes_per_hour between 0 and 1099511627776);
comment on column verification_clients.items_per_hour is
    'A copy of the account''s batch_items_per_hour (account_limits), kept for replicas on code older than 0457; read by nothing since.';
comment on column verification_clients.in_flight is
    'A copy of the account''s batch_items_in_flight (account_limits), kept for replicas on code older than 0457; read by nothing since.';
comment on column verification_clients.bytes_per_hour is
    'A copy of the account''s batch_bytes_per_hour (account_limits), kept for replicas on code older than 0457; read by nothing since.';
