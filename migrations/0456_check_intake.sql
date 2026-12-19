-- Check-only submissions at intake (ADR 0056, decision 1): a client compiles a Lean module itself,
-- uploads the delta export `qed-export --delta` wrote, and asks QED's kernels to check it. QED
-- compiles nothing. Everything here is off until QED_EXPORT_CHECKS names an environment.

-- An export an account uploaded, as the intake scan found it: its bytes are in the blob store
-- under their SHA-256. An account uploads the same bytes once (the key), whatever it then asks.
create table check_exports (
    owner_id uuid not null references identities(id),
    sha256 text not null check (sha256 ~ '^[0-9a-f]{64}$'),
    bytes bigint not null check (bytes between 1 and 16777216),
    lines bigint not null check (lines > 0),
    declarations integer not null check (declarations between 0 and 20000),
    imports text[] not null check (cardinality(imports) <= 256),
    format_version text not null,
    lean_githash text not null,
    depth integer not null check (depth >= 0),
    uploaded_at timestamptz not null default now(),
    primary key (owner_id, sha256)
);

-- How many checks an account may have in flight (decision 10, owner question 7). An account
-- without a row has 4. The owner sets a client's number; the site only reads it.
create table check_accounts (
    owner_id uuid primary key references identities(id),
    in_flight integer not null check (in_flight between 1 and 1000),
    updated_at timestamptz not null default now()
);

-- One check. `lane` checks count against their account's cap: over it a check waits as `queued`
-- until `deadline_at`, then ends with `in_flight_cap` without a run. `batch` checks are items of a
-- verification batch: they wait their turn on the batch path, with no cap and no deadline.
-- `run_id` is the run the check kind made (ADR 0056 Work 6); `code` says why a check ended without
-- a verdict. A repeated request finds its check by `request_sha256`.
create table checks (
    id uuid primary key default gen_random_uuid(),
    owner_id uuid not null references identities(id),
    environment text not null,
    export_sha256 text not null,
    request_sha256 text not null check (request_sha256 ~ '^[0-9a-f]{64}$'),
    request jsonb not null check (jsonb_typeof(request) = 'object'),
    path text not null check (path in ('lane', 'batch')),
    state text not null check (state in ('queued', 'running', 'ended')),
    verdict text check (verdict in ('pass', 'fail')),
    code text,
    message text,
    next text,
    run_id uuid,
    verification_id uuid,
    batch_id uuid references verification_batches(id),
    ordinal integer check (ordinal between 0 and 99),
    client_key text,
    created_at timestamptz not null default now(),
    deadline_at timestamptz,
    started_at timestamptz,
    ended_at timestamptz,
    foreign key (owner_id, export_sha256) references check_exports(owner_id, sha256),
    -- A lane check waits with a deadline; a batch check without one.
    check (path = 'batch' or state <> 'queued' or deadline_at is not null),
    check ((path = 'batch') = (batch_id is not null)),
    check ((batch_id is null) = (ordinal is null) and (batch_id is null) = (client_key is null)),
    -- An ended check has a verdict or says why it has none.
    check (state <> 'ended' or (ended_at is not null and (verdict is not null or code is not null))),
    unique (batch_id, ordinal),
    unique (batch_id, client_key)
);

-- An account's checks, newest first (`GET /api/v1/checks`).
create index checks_owner_recent on checks (owner_id, created_at desc, id desc);
-- A repeated request.
create index checks_request on checks (owner_id, request_sha256, created_at desc);
-- What admission reads: an account's open checks, and the queued checks of all accounts.
create index checks_open on checks (owner_id, path, state) where state <> 'ended';
create index checks_waiting on checks (created_at) where state = 'queued';
create index checks_running on checks (started_at) where state = 'running';

-- What a person follows changed: a check's state. The site's listener wakes the streams of
-- `GET /api/v1/checks/{id}/events` on the channel the course checks and drafts use (migration
-- 0441). The payload is the check's id, never anything of the check itself.
create or replace function checks_notify() returns trigger
    language plpgsql as $$
begin
    perform pg_notify('qed_check', new.id::text);
    return null;
end
$$;

create trigger checks_notify
    after insert or update of state on checks
    for each row
    execute function checks_notify();

-- The site records uploads and checks and moves checks through admission; the worker reads and
-- writes them by the default privileges (migration 0401). Nobody else writes them.
grant insert on check_exports to qed_web_access;
grant insert, update on checks to qed_web_access;
