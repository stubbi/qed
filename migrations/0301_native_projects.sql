create table native_tokens (
    id uuid primary key default gen_random_uuid(),
    owner_id uuid not null references identities(id),
    token_sha256 text not null unique check (length(token_sha256) = 64),
    expires_at timestamptz not null,
    revoked_at timestamptz,
    created_at timestamptz not null default now()
);

create table native_releases (
    id uuid primary key default gen_random_uuid(),
    candidate_id uuid not null unique references candidates(id),
    verification_id uuid not null unique references verifications(id),
    account text not null,
    project text not null,
    revision jsonb not null,
    results jsonb not null,
    published_at timestamptz not null default now()
);
