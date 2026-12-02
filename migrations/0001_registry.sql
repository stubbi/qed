-- QED registry schema, version 1.
-- Verdicts and attestations are append-only: no UPDATE or DELETE path exists for them in code.

create extension if not exists pg_trgm;

create table sources (
    id           text primary key,                -- 'mathlib', 'left-to-solve', 'submissions'
    name         text not null,
    kind         text not null check (kind in ('library', 'catalogue', 'feed', 'submissions', 'repository')),
    url          text,
    licence      text,
    description  text,
    config       jsonb not null default '{}',
    created_at   timestamptz not null default now()
);

create table environments (
    id            text primary key,               -- '<toolchain>-<8 hex of manifest>', as PISA names versions
    toolchain     text not null,                  -- 'leanprover/lean4:v4.36.0'
    packages      jsonb not null default '{}',    -- {"mathlib": "<rev>", ...}
    image_digest  text,
    kernels       jsonb not null default '[]',    -- [{"name": "nanoda", "version": "..."}]
    created_at    timestamptz not null default now()
);

create table projects (
    id           uuid primary key default gen_random_uuid(),
    slug         text not null unique,            -- 'mathlib', 'left-to-solve', 'openai-navier-stokes'
    source_id    text not null references sources(id),
    name         text not null,
    repo_url     text,
    homepage     text,
    licence      text,
    description  text,
    fields       text[] not null default '{}',   -- 'mathematics/number-theory', 'physics/quantum-mechanics'
    created_at   timestamptz not null default now()
);

create table builds (
    id               uuid primary key default gen_random_uuid(),
    project_id       uuid not null references projects(id),
    commit           text not null,
    environment_id   text references environments(id),
    toolchain        text not null,
    manifest_sha256  text,
    created_at       timestamptz not null default now(),
    unique (project_id, commit, toolchain)
);

create table candidates (
    id            uuid primary key default gen_random_uuid(),
    source_id     text not null references sources(id),
    external_id   text not null,                  -- the source's own id, e.g. Left to Solve problem id
    kind          text not null check (kind in ('build', 'pair')),
    project_id    uuid references projects(id),
    payload       jsonb not null default '{}',    -- repo, commit, files, upstream provenance (never trusted)
    state         text not null default 'new' check (state in ('new', 'queued', 'running', 'verified', 'failed', 'fault', 'skipped')),
    reason        text,
    created_at    timestamptz not null default now(),
    updated_at    timestamptz not null default now(),
    unique (source_id, external_id)
);

create table verifications (
    id                  uuid primary key default gen_random_uuid(),
    candidate_id        uuid references candidates(id),
    build_id            uuid references builds(id),
    environment_id      text references environments(id),
    verifier_version    text not null,
    started_at          timestamptz not null,
    finished_at         timestamptz not null,
    result              text not null check (result in ('pass', 'fail', 'fault')),
    reason              text,
    kernels             jsonb not null default '[]',   -- [{"name", "version", "verdict", "seconds"}]
    stats               jsonb not null default '{}',   -- declarations, wall and CPU seconds, peak memory
    attestation         jsonb not null,
    attestation_sha256  text not null unique,
    created_at          timestamptz not null default now()
);

create table declarations (
    id              uuid primary key default gen_random_uuid(),
    verification_id uuid not null references verifications(id),
    name            text not null,                -- full Lean name
    kind            text not null,                -- theorem, def, instance, inductive, axiom, ...
    module          text,
    file            text,
    line            int,
    type_text       text not null,                -- pretty-printed statement, display only
    type_sha256     text not null,                -- of the exported type: the statement's identity
    value_sha256    text,
    axioms          text[] not null default '{}',
    docstring       text,
    uses            text[] not null default '{}', -- constants the type and value refer to
    unique (verification_id, name)
);
create index declarations_name_trgm on declarations using gin (name gin_trgm_ops);
create index declarations_type_sha on declarations (type_sha256);

create table theorems (
    id                        uuid primary key default gen_random_uuid(),
    project_id                uuid not null references projects(id),
    name                      text not null,
    slug                      text not null unique,     -- '{project}/{Lean.Name}'
    title                     text,                     -- from the docstring or the source, labelled as the author's
    fields                    text[] not null default '{}',
    latest_declaration_id     uuid references declarations(id),
    latest_verification_id    uuid references verifications(id),
    status                    text not null check (status in ('verified', 'conditional', 'failed', 'pending')),
    first_verified_at         timestamptz,
    last_verified_at          timestamptz,
    search                    tsvector,
    unique (project_id, name)
);
create index theorems_search on theorems using gin (search);
create index theorems_name_trgm on theorems using gin (name gin_trgm_ops);
create index theorems_last_verified on theorems (last_verified_at desc);

create table log_entries (
    seq                 bigint primary key,
    prev                text not null,
    verification_id     uuid not null unique references verifications(id),
    attestation_sha256  text not null,
    entry_sha256        text not null unique,
    created_at          timestamptz not null default now()
);

create table log_heads (
    seq         bigint primary key references log_entries(seq),
    head        text not null,
    key_id      text not null,
    signature   text not null,                    -- ed25519 over 'qed-log-head/v1\n{seq}\n{head}'
    created_at  timestamptz not null default now()
);

create table jobs (
    id          uuid primary key default gen_random_uuid(),
    kind        text not null,
    payload     jsonb not null default '{}',
    priority    int not null default 100,         -- lower runs first
    state       text not null default 'queued' check (state in ('queued', 'running', 'done', 'failed')),
    attempts    int not null default 0,
    run_after   timestamptz not null default now(),
    locked_by   text,
    locked_at   timestamptz,
    last_error  text,
    created_at  timestamptz not null default now(),
    updated_at  timestamptz not null default now()
);
create index jobs_ready on jobs (priority, run_after) where state = 'queued';

create table submissions (
    id           uuid primary key default gen_random_uuid(),
    candidate_id uuid references candidates(id),
    via          text not null check (via in ('web', 'api', 'mcp')),
    contact      text,
    ip_hash      text,
    created_at   timestamptz not null default now()
);
