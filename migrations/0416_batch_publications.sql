-- Publication of verified batch items from a public source
-- (docs/decisions/0045-publish-verified-batch-items.md). New tables, and one change to an
-- existing one: an attestation may now be carried by one private and one public verification.

-- One check of a repository at a commit. Its result serves every item that names them.
-- `check_id` names the attempt under way: its work directory and Kubernetes objects are
-- `qed-run-<check_id>`, so the reaper keeps them while `check_job`, the one job that checks the
-- source at a time, runs.
create table publication_sources (
    id              uuid primary key default gen_random_uuid(),
    repository      text not null check (repository ~ '^https://github\.com/[A-Za-z0-9-]+/[A-Za-z0-9._-]+$'),
    repo_key        text not null,
    commit          text not null check (commit ~ '^[0-9a-f]{40}$'),
    state           text not null default 'queued' check (state in ('queued', 'confirmed', 'refused')),
    reason          text,
    detail          text,
    licence         text,
    licence_path    text,
    licence_blob    text check (licence_blob ~ '^[0-9a-f]{40}$'),
    licence_sha256  text check (licence_sha256 ~ '^[0-9a-f]{64}$'),
    notice_path     text,
    notice_text     text check (length(notice_text) <= 65536),
    notice_blob     text check (notice_blob ~ '^[0-9a-f]{40}$'),
    files           integer,
    check_id        uuid,
    check_job       uuid references jobs(id),
    checked_at      timestamptz,
    created_at      timestamptz not null default now(),
    unique (repo_key, commit)
);

-- The blob id of every `.lean` file of a confirmed check, as the worker read it from tree objects
-- that hash to the commit.
create table publication_source_files (
    source_id  uuid not null references publication_sources(id),
    path       text not null,
    blob       text not null check (blob ~ '^[0-9a-f]{40}$'),
    primary key (source_id, path)
);

-- The `publish` jobs of a source, newest last: the latest says whether its check is still being
-- tried. Every request that needs the worker queues one.
create table publication_source_jobs (
    job_id      uuid primary key references jobs(id),
    source_id   uuid not null references publication_sources(id),
    created_at  timestamptz not null default now()
);
create index publication_source_jobs_source on publication_source_jobs (source_id, created_at);

-- A batch item a client asked QED to publish, from one source. `state` is the worker's progress;
-- `published` names the public verification it recorded. An item has at most one publication that
-- is not `source_refused`: a refused one may be asked again from another source.
create table batch_publications (
    batch_id         uuid not null,
    ordinal          integer not null,
    source_id        uuid not null references publication_sources(id),
    state            text not null default 'checking_source'
                     check (state in ('checking_source', 'source_refused', 'waiting', 'not_listable', 'published')),
    reason           text,
    detail           text,
    candidate_id     uuid references candidates(id),
    verification_id  uuid references verifications(id),
    requested_at     timestamptz not null default now(),
    updated_at       timestamptz not null default now(),
    primary key (batch_id, ordinal, source_id),
    foreign key (batch_id, ordinal) references verification_batch_items(batch_id, ordinal),
    check ((state = 'published') = (verification_id is not null))
);
create unique index batch_publications_live on batch_publications (batch_id, ordinal)
    where state <> 'source_refused';
create index batch_publications_pending on batch_publications (source_id) where state = 'checking_source';
create index batch_publications_waiting on batch_publications (source_id) where state = 'waiting';
create index batch_publications_candidate on batch_publications (candidate_id) where candidate_id is not null;

-- The publication of a private pass: the public verification that carries the private one's sealed
-- attestation, and the record its log entry seals (`qed.publication/v1`: the attestation's
-- SHA-256, the repository and commit, each file's path, role, git blob id and SHA-256, the licence
-- and notice blob ids, and when QED read the source). Evidence: appended once, never changed.
create table publication_records (
    verification_id          uuid primary key references verifications(id),
    private_verification_id  uuid not null unique references verifications(id),
    source_id                uuid not null references publication_sources(id),
    record                   jsonb not null,
    record_sha256            text not null unique check (record_sha256 ~ '^[0-9a-f]{64}$'),
    created_at               timestamptz not null default now()
);
revoke update, delete on publication_records from qed_worker_access;

-- The public verification of a publication carries the private verification's attestation and
-- its digest, so an attestation is unique per visibility instead of overall.
alter table verifications drop constraint verifications_attestation_sha256_key;
create unique index verifications_attestation_visibility on verifications (attestation_sha256, visibility);

-- Contributors a client reported for a published item. A GitHub login has an identity
-- (`github:<login in lower case>`); another provider's handle stays text.
create table reported_credits (
    candidate_id  uuid not null references candidates(id),
    provider      text not null,
    handle        text not null,
    identity_id   uuid references identities(id),
    reported_by   uuid not null references identities(id),
    batch_id      uuid not null,
    ordinal       integer not null,
    created_at    timestamptz not null default now(),
    primary key (candidate_id, provider, handle, reported_by)
);
create index reported_credits_identity on reported_credits (identity_id) where identity_id is not null;

-- A reported GitHub identity claimed by the account that signed in with that login, and the
-- GitHub ID it signed in with. A claim stays with that account.
create table reported_identity_claims (
    identity_id  uuid primary key references identities(id),
    account_id   uuid not null references identities(id),
    github_id    text not null check (github_id ~ '^[0-9]{1,20}$'),
    claimed_at   timestamptz not null default now()
);
create index reported_identity_claims_account on reported_identity_claims (account_id);

-- A source's request, relayed by the client, to withdraw a published item. The worker applies it
-- and sets `applied_at`. No verdict, attestation or log entry changes.
create table publication_withdrawals (
    batch_id      uuid not null,
    ordinal       integer not null,
    reason        text not null check (length(reason) between 1 and 500),
    requested_at  timestamptz not null default now(),
    applied_at    timestamptz,
    primary key (batch_id, ordinal),
    foreign key (batch_id, ordinal) references verification_batch_items(batch_id, ordinal)
);

-- The site records publication requests, withdrawals and claims, by the columns a request names:
-- it can neither confirm a source nor mark an item published. The worker writes the rest.
grant insert (repository, repo_key, commit) on publication_sources to qed_web_access;
grant insert (job_id, source_id) on publication_source_jobs to qed_web_access;
grant insert (batch_id, ordinal, source_id, state, reason, detail) on batch_publications to qed_web_access;
-- Asking again for an item refused for what GitHub showed; the worker checks the source again.
grant update (requested_at) on batch_publications to qed_web_access;
grant insert (batch_id, ordinal, reason) on publication_withdrawals to qed_web_access;
grant insert (identity_id, account_id, github_id) on reported_identity_claims to qed_web_access;
