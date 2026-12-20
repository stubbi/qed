-- Limits of check uploads (ADR 0056, Work 7; stubbi/qed#357, review round 2). Nothing is written
-- here while `QED_EXPORT_CHECKS` names no environment.
--
-- Adding columns to `limit_plans` and `account_limits` takes a short exclusive lock on each; a
-- lock that is not granted in 5 s fails the migration rather than queueing the site's reads of
-- limits behind it; run it again.
set local lock_timeout = '5s';

-- The sources of an account's checks, once each by SHA-256: a check's source counts against the
-- account's upload bytes of the last day when it is new to the account, and a resend of the same
-- source adds nothing. The bytes are in the blob store, which keeps them: a sealed check's record
-- names its source, and its page shows it. The site's sweep deletes rows older than 7 days.
create table check_sources (
    owner_id    uuid not null references identities(id),
    sha256      text not null check (sha256 ~ '^[0-9a-f]{64}$'),
    bytes       bigint not null check (bytes between 1 and 262144),
    created_at  timestamptz not null default now(),
    primary key (owner_id, sha256)
);
create index check_sources_owner_created on check_sources (owner_id, created_at);

-- An upload that recorded no export, charged against the account's upload bytes of the last day,
-- so holding an upload slot is never free: one QED stopped reading because it was too slow,
-- passed its deadline or broke off, at its declared length (16 MiB without one), and one it read
-- and refused (a limit, the budget, a SHA-256 other than its address), at the bytes it read
-- (`upload_refused`). The sweep deletes rows older than 7 days.
create table check_upload_charges (
    id          uuid primary key default gen_random_uuid(),
    owner_id    uuid not null references identities(id),
    bytes       bigint not null check (bytes between 1 and 16777216),
    reason      text not null
                check (reason in ('upload_too_slow', 'upload_timeout', 'upload_broken', 'upload_refused')),
    created_at  timestamptz not null default now()
);
create index check_upload_charges_owner_created on check_upload_charges (owner_id, created_at);

-- How many exports an account may upload at once to one site process: 1 on every plan until the
-- owner raises one account's, as with the other limits of `account_limits`.
alter table limit_plans add column export_uploads_at_once integer not null default 1
    check (export_uploads_at_once between 1 and 64);
alter table account_limits add column export_uploads_at_once integer
    check (export_uploads_at_once between 1 and 64);
comment on column account_limits.export_uploads_at_once is
    'Exports the account may upload at once to one site process; null takes the plan''s.';

grant insert, delete on check_sources, check_upload_charges to qed_web_access;
