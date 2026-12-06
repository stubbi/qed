-- Sign-in for people (docs/decisions/0013-accounts-and-attribution.md). Additive: new tables only.
-- Described for the site in docs/schema-changes.md.

-- A GitHub account that signs in to a QED account, by GitHub's immutable numeric ID. The login is
-- what GitHub called the account when it last signed in; it can change and is never a key.
create table account_logins (
    provider     text not null check (provider in ('github')),
    subject      text not null check (subject ~ '^[0-9]{1,20}$'),
    identity_id  uuid not null references identities(id),
    login        text not null,
    created_at   timestamptz not null default now(),
    seen_at      timestamptz not null default now(),
    primary key (provider, subject)
);
create index account_logins_identity on account_logins (identity_id);

-- An email address proved with a code, in lower case.
create table account_emails (
    email        text primary key check (email = lower(email) and length(email) between 3 and 254),
    identity_id  uuid not null references identities(id),
    verified_at  timestamptz not null default now()
);
create index account_emails_identity on account_emails (identity_id);

-- A six-digit code sent to an address: its hash, five tries, ten minutes.
create table sign_in_codes (
    id           uuid primary key default gen_random_uuid(),
    email        text not null check (email = lower(email)),
    code_sha256  text not null check (length(code_sha256) = 64),
    attempts     int not null default 0 check (attempts between 0 and 5),
    expires_at   timestamptz not null,
    used_at      timestamptz,
    created_at   timestamptz not null default now()
);
create index sign_in_codes_email on sign_in_codes (email, created_at desc);

-- What a sign-in proved for someone who has no account yet, until they choose a handle. One hour.
create table sign_in_pending (
    token_sha256  text primary key check (length(token_sha256) = 64),
    provider      text check (provider in ('github')),
    subject       text,
    login         text,
    email         text,
    name          text,
    -- The GitHub owner whose repositories the account claims, after QED checked with GitHub that
    -- this account owns them.
    claim_login   text,
    expires_at    timestamptz not null
);

-- A GitHub account's repositories, claimed by the person who signed in as it, after QED checked
-- with GitHub that the account owns them. `login` is in lower case, as repository keys are.
create table owner_claims (
    login        text primary key check (login = lower(login)),
    identity_id  uuid not null references identities(id),
    github_id    text not null,
    claimed_at   timestamptz not null default now()
);
create index owner_claims_identity on owner_claims (identity_id);
