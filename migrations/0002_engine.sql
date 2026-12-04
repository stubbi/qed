-- Engine, version 2: runs and steps, the job queue's leases, witnesses, Rekor anchors, identities,
-- visibility, catalogue items. Additive: new tables, new columns with defaults, wider checks.
-- Every change here is described for the site in docs/schema-changes.md.

-- People, organisations and agent configurations QED knows as such. Free text a source supplies
-- (a handle in a proof file, a model name) stays in `provenance` and is never an identity by itself.
create table identities (
    id            uuid primary key default gen_random_uuid(),
    kind          text not null check (kind in ('person', 'organisation', 'agent')),
    handle        text unique,                    -- 'github:alice', 'agent:claude-code/opus-5.5'
    display_name  text not null,
    url           text,
    created_at    timestamptz not null default now()
);

-- Records that could become private carry an owner and a visibility, public by default.
alter table projects      add column owner_id uuid references identities(id),
                          add column visibility text not null default 'public' check (visibility in ('public', 'private'));
alter table builds        add column visibility text not null default 'public' check (visibility in ('public', 'private'));
alter table candidates    add column owner_id uuid references identities(id),
                          add column visibility text not null default 'public' check (visibility in ('public', 'private')),
                          add column attempts int not null default 0,
                          -- S, M, L, XL: what a run costs (docs/verification.md, "Scheduling").
                          add column cost_class text not null default 'M' check (cost_class in ('S', 'M', 'L', 'XL'));
-- `parked`: waiting for capacity QED does not have (an XL project), with the reason in `reason`.
alter table candidates drop constraint candidates_state_check;
alter table candidates add constraint candidates_state_check
    check (state in ('new', 'queued', 'running', 'verified', 'failed', 'fault', 'skipped', 'parked'));
alter table verifications add column owner_id uuid references identities(id),
                          add column visibility text not null default 'public' check (visibility in ('public', 'private')),
                          add column kind text check (kind in ('pair', 'project')),
                          add column runner text not null default 'qed',
                          add column subject_sha256 text,
                          add column run_id uuid;
create index verifications_candidate on verifications (candidate_id, finished_at desc);
create index verifications_subject on verifications (subject_sha256);
create index candidates_state on candidates (state, updated_at);

-- The measured kernel configuration of an environment, and the reference its core check used.
alter table environments add column kernel_profile text,
                         add column reference_sha256 text,
                         add column profile jsonb not null default '{}';

-- "Has this statement been proved already?": statement hashes, indexed.
alter table declarations add column statement_sha256 text;
create index declarations_statement_sha on declarations (statement_sha256);

alter table theorems add column kind text not null default 'declaration' check (kind in ('declaration', 'pair')),
                     add column polarity text check (polarity in ('proof', 'disproof')),
                     add column statement_sha256 text,
                     add column visibility text not null default 'public' check (visibility in ('public', 'private'));
alter table theorems drop constraint theorems_status_check;
alter table theorems add constraint theorems_status_check
    check (status in ('verified', 'conditional', 'failed', 'pending', 'incomplete'));
create index theorems_statement_sha on theorems (statement_sha256);

-- A run while it happens: its steps and their logs, written as they run, so the site can show them
-- live. Operational records: a finished run points at its sealed verification, which is what counts.
create table runs (
    id               uuid primary key,
    candidate_id     uuid references candidates(id),
    job_id           uuid references jobs(id),
    kind             text not null check (kind in ('pair', 'project')),
    runner           text not null default 'qed',          -- 'qed', 'qed-second'
    state            text not null default 'running' check (state in ('running', 'finished', 'abandoned')),
    environment_id   text references environments(id),
    subject_sha256   text,
    owner_id         uuid references identities(id),
    visibility       text not null default 'public' check (visibility in ('public', 'private')),
    result           text check (result in ('pass', 'fail', 'fault')),
    verification_id  uuid unique references verifications(id),
    started_at       timestamptz not null default now(),
    finished_at      timestamptz,
    updated_at       timestamptz not null default now()
);
create index runs_candidate on runs (candidate_id, started_at desc);

create table run_steps (
    run_id               uuid not null references runs(id),
    idx                  int not null,
    name                 text not null,
    kind                 text not null check (kind in ('fetch', 'build', 'export', 'analyze', 'kernel', 'compare', 'seal')),
    state                text not null check (state in ('pending', 'running', 'done')),
    command              text[] not null default '{}',
    image                text,
    sandbox              text,
    started_at           timestamptz,
    finished_at          timestamptz,
    wall_ms              bigint,
    cpu_ms               bigint,
    peak_memory_bytes    bigint,
    exit_code            int,
    signal               int,
    verdict              text check (verdict in ('ok', 'rejected', 'fault', 'skipped', 'not_applicable')),
    counts               boolean not null default true,
    reason               text,
    log_sha256           text,                 -- the stored log in the blob store: sha256/<2 hex>/<hex>
    log_bytes            bigint,
    log_stored_bytes     bigint,
    log_truncated        boolean,
    log_stream_sha256    text,
    outputs              jsonb not null default '{}',
    primary key (run_id, idx)
);

-- Log text while a step runs, in order. Deleted once the step's log is in the blob store.
create table run_log_chunks (
    run_id      uuid not null references runs(id),
    step_idx    int not null,
    seq         int not null,
    data        bytea not null,
    created_at  timestamptz not null default now(),
    primary key (run_id, step_idx, seq)
);

-- Objects in the blob store (logs, exports, attestations), by content.
create table blobs (
    sha256      text primary key,
    bytes       bigint not null,
    kind        text not null check (kind in ('log', 'export', 'attestation', 'other')),
    stored_at   timestamptz not null default now()
);

-- The job queue: leases instead of bare locks, idempotency keys, a bounded number of attempts.
alter table jobs add column lease_expires_at timestamptz,
                 add column idempotency_key text,
                 add column max_attempts int not null default 5,
                 add column finished_at timestamptz,
                 add column cost_class text not null default 'M' check (cost_class in ('S', 'M', 'L', 'XL'));
create index jobs_ready_class on jobs (cost_class, priority, run_after) where state = 'queued';
create unique index jobs_idempotency on jobs (idempotency_key) where idempotency_key is not null;
create index jobs_lease on jobs (lease_expires_at) where state = 'running';

-- The log's public keys, published at /.well-known/qed-log-key.json.
create table signing_keys (
    key_id          text primary key,
    algorithm       text not null default 'ed25519',
    public_key      text not null,                -- base64 of the 32-byte key
    public_key_pem  text not null,
    created_at      timestamptz not null default now(),
    retired_at      timestamptz
);

-- Where a signed head was anchored: the Sigstore Rekor entry and its inclusion proof.
create table log_head_anchors (
    seq                     bigint not null references log_heads(seq),
    service                 text not null default 'rekor',
    url                     text not null,
    entry_uuid              text not null,
    log_index               bigint not null,
    log_id                  text,
    integrated_time         timestamptz,
    body                    text not null,        -- base64 of the entry Rekor stored
    inclusion_proof         jsonb not null,
    signed_entry_timestamp  text,
    created_at              timestamptz not null default now(),
    primary key (seq, service)
);

-- Witnesses: anyone who re-runs verifications and signs the result with a registered key.
create table witnesses (
    key_id           text primary key,            -- 'ed25519:<16 hex>'
    display_name     text not null,
    url              text,
    public_key       text not null,
    operated_by_qed  boolean not null default false,
    identity_id      uuid references identities(id),
    created_at       timestamptz not null default now(),
    revoked_at       timestamptz
);

create table witness_runs (
    id                  uuid primary key default gen_random_uuid(),
    witness_key_id      text not null references witnesses(key_id),
    subject_sha256      text not null,
    verification_id     uuid references verifications(id),   -- QED's run it was compared with
    submission          jsonb not null,                      -- the signed payload, as received
    submission_sha256   text not null unique,
    signature           text not null,
    attestation_sha256  text not null,
    result              text not null check (result in ('pass', 'fail', 'fault')),
    agreement           text not null check (agreement in ('agree', 'partial', 'disagree', 'different_subject', 'no_qed_run')),
    agreement_detail    jsonb not null default '{}',
    received_at         timestamptz not null default now()
);
create index witness_runs_subject on witness_runs (subject_sha256);
create index witness_runs_verification on witness_runs (verification_id);

-- What a source says about a candidate, as it said it: authors, models, its own verdicts. Never a
-- verdict here; `identity_id` is set only when the source's handle is linked to a known identity.
create table provenance (
    id            uuid primary key default gen_random_uuid(),
    candidate_id  uuid not null references candidates(id),
    source_id     text not null references sources(id),
    fetched_at    timestamptz not null default now(),
    claim         jsonb not null,
    identity_id   uuid references identities(id),
    unique (candidate_id, source_id)
);

-- A catalogue source's own structure: problems, statements, reductions and their steps.
create table catalogue_items (
    source_id           text not null references sources(id),
    external_id         text not null,
    kind                text not null check (kind in ('problem', 'statement', 'reduction', 'step')),
    parent_external_id  text,
    title               text,
    data                jsonb not null default '{}',
    content_sha256      text,
    updated_at          timestamptz not null default now(),
    primary key (source_id, external_id)
);
create index catalogue_items_parent on catalogue_items (source_id, parent_external_id);

-- Where each ingest adapter got to.
create table source_cursors (
    source_id   text primary key references sources(id),
    cursor      jsonb not null default '{}',
    updated_at  timestamptz not null default now()
);
