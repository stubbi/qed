-- A cache for identical inputs (docs/decisions/0055, decision 7; docs/decisions/0025, decision 3;
-- docs/verification.md, "Identical inputs"). Additive: three new tables. Described for the site
-- in docs/schema-changes.md. No verdict or attestation changes: a row here only points at a
-- verification the worker recorded.

-- What each live worker verifies with: per route (`source:<toolchain>`, `course:<toolchain>`,
-- `pair:<environment>`), the SHA-256 of everything a verdict of that route depends on except the
-- input (`qed_core::db::input_cache::prefix`). The worker writes its row before it takes a job,
-- replaces it every 15 seconds and removes it when it stops. The site answers from the cache only
-- while every live worker names the same prefix for the route, so a reused verdict never crosses a
-- change of verifier, environment, kernel profile or policy, a rollout included.
create table input_cache_workers (
    worker_id        text primary key,
    verifier_sha256  text not null check (verifier_sha256 ~ '^[0-9a-f]{64}$'),
    routes           jsonb not null check (jsonb_typeof(routes) = 'object'),
    seen_at          timestamptz not null default now()
);

-- Verdicts that may answer a later identical input. The worker writes one row in the transaction
-- that records a pass or a fail of an ordinary run of a source or a pair, and removes every row
-- of a candidate when it records a later pass or fail of it, so a superseded verdict never
-- answers. A fault writes nothing and removes nothing: it is no verdict.
--
-- A row is found only by a digest of the asker's scope and the key, never by the key alone:
-- `owner_sha256` for the candidate's owner (none for a candidate without one), `public_sha256`
-- once the verification is public. An
-- asker's lookup reads its own scope and the public one, and never a row of another owner's
-- private scope, so a private verdict of another account gives neither a hit nor a hint
-- (docs/decisions/0025, decision 3, "Visibility").
create table input_cache (
    verification_id  uuid primary key references verifications(id),
    candidate_id     uuid not null references candidates(id),
    key_sha256       text not null check (key_sha256 ~ '^[0-9a-f]{64}$'),
    owner_sha256     text check (owner_sha256 ~ '^[0-9a-f]{64}$'),
    public_sha256    text check (public_sha256 ~ '^[0-9a-f]{64}$'),
    verified_at      timestamptz not null,
    created_at       timestamptz not null default now(),
    check (owner_sha256 is not null or public_sha256 is not null)
);
create index input_cache_owner on input_cache (owner_sha256, verified_at desc)
    where owner_sha256 is not null;
create index input_cache_public on input_cache (public_sha256, verified_at desc)
    where public_sha256 is not null;
create index input_cache_candidate on input_cache (candidate_id);
-- The site makes a row public when it publishes the draft's verification (`native::publish`).
grant update (public_sha256) on input_cache to qed_web_access;

-- A draft answered from the cache: its own record, pointing at the verification that answers it,
-- with that verification's attestation digest and date (`reused_from`). The site writes it in the
-- transaction that makes the draft. No run, job or verification is made or copied. When the owner
-- later asks for a fresh run of the draft, its job is queued and the row stays as history; the
-- draft then answers from its own run.
create table input_cache_hits (
    candidate_id        uuid primary key references candidates(id),
    verification_id     uuid not null references verifications(id),
    key_sha256          text not null check (key_sha256 ~ '^[0-9a-f]{64}$'),
    attestation_sha256  text not null check (attestation_sha256 ~ '^[0-9a-f]{64}$'),
    verified_at         timestamptz not null,
    created_at          timestamptz not null default now()
);
create index input_cache_hits_verification on input_cache_hits (verification_id);
grant insert on input_cache_hits to qed_web_access;
