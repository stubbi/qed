-- Passkeys (docs/decisions/0013-accounts-and-attribution.md). Additive: new tables only.
-- Described for the site in docs/schema-changes.md.

-- A passkey: its credential ID, the account it signs in to, and its public key. ES256 keys are
-- the 65-byte uncompressed point, EdDSA keys the 32-byte key.
create table passkeys (
    credential_id  bytea primary key check (length(credential_id) between 1 and 1023),
    identity_id    uuid not null references identities(id),
    alg            int not null check (alg in (-7, -8)),
    public_key     bytea not null check (length(public_key) in (32, 65)),
    sign_count     bigint not null default 0 check (sign_count >= 0),
    name           text not null default 'Passkey',
    created_at     timestamptz not null default now(),
    last_used_at   timestamptz
);
create index passkeys_identity on passkeys (identity_id);

-- A challenge QED handed out, for five minutes and one use. Registration names the account.
create table passkey_challenges (
    challenge    bytea primary key check (length(challenge) = 32),
    identity_id  uuid references identities(id),
    expires_at   timestamptz not null
);
