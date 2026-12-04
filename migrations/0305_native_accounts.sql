create table native_credentials (
    owner_id uuid primary key references identities(id),
    password_hash text not null,
    recovery_sha256 text not null unique check (length(recovery_sha256) = 64)
);

alter table native_tokens add column label text not null default 'Access token';
alter table native_tokens add column browser_only boolean not null default false;

create index native_tokens_owner_active on native_tokens (owner_id, expires_at)
    where revoked_at is null;

create table native_enrollments (
    id uuid primary key default gen_random_uuid(),
    owner_id uuid not null references identities(id),
    token_sha256 text not null unique check (length(token_sha256) = 64),
    expires_at timestamptz not null default now() + interval '24 hours',
    consumed_at timestamptz
);
