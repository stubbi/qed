-- Private verification requests from independent clients. A credential permits only
-- this API; it does not impersonate a contributor or publish native releases.
create table verification_clients (
    owner_id uuid primary key references identities(id),
    environments text[] not null check (cardinality(environments) > 0),
    items_per_hour integer not null check (items_per_hour between 1 and 10000),
    in_flight integer not null check (in_flight between 1 and 10000),
    bytes_per_hour bigint not null check (bytes_per_hour between 1 and 1073741824),
    enabled boolean not null default false
);
create table verification_client_tokens (
    id uuid primary key default gen_random_uuid(),
    owner_id uuid not null references verification_clients(owner_id),
    token_sha256 text not null unique check (length(token_sha256) = 64),
    expires_at timestamptz not null,
    revoked_at timestamptz
);
create table verification_batches (
    id uuid primary key default gen_random_uuid(),
    owner_id uuid not null references verification_clients(owner_id),
    request_id uuid not null,
    request_sha256 text not null check (length(request_sha256) = 64),
    item_count integer not null check (item_count between 1 and 100),
    body_bytes bigint not null check (body_bytes > 0),
    created_at timestamptz not null default now(),
    unique(owner_id, request_id)
);
create index verification_batches_owner_time on verification_batches(owner_id, created_at);
create table verification_batch_items (
    batch_id uuid not null references verification_batches(id),
    ordinal integer not null check (ordinal between 0 and 99),
    client_key text not null,
    candidate_id uuid not null unique references candidates(id),
    job_id uuid not null unique references jobs(id),
    origin jsonb,
    contributors jsonb not null default '[]'::jsonb check (jsonb_typeof(contributors) = 'array'),
    primary key(batch_id, ordinal),
    unique(batch_id, client_key)
);
