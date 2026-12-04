create table native_sessions (
    session_sha256 text primary key check (length(session_sha256) = 64),
    token_id uuid not null references native_tokens(id),
    expires_at timestamptz not null,
    created_at timestamptz not null default now()
);
create index native_sessions_expires on native_sessions (expires_at);
