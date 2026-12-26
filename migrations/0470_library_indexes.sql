-- The library index of a pinned library image (ADR 0057, decision 2 and Work 2;
-- docs/library-index.md): one row per image digest, and one row per part, the step that indexes a
-- run of the image's modules. An image with a new digest gets an index of its own; when it is
-- begun, the environment's indexes of other digests are superseded, their rows deleted in batches,
-- and they answer nothing. Nothing reads the index until ADR 0057's Work 4.
create table library_indexes (
    image_sha256   text primary key check (image_sha256 ~ '^[0-9a-f]{64}$'),
    environment_id text not null,
    -- The image reference with its digest.
    image          text not null,
    -- ADR 0058, decision 1: `given` for an image QED takes as it is, `replayed` for one its
    -- counted kernels replay. Every row of the index carries it.
    basis          text not null check (basis in ('given', 'replayed')),
    -- `qed.library-index/v1`, and the Lean build `qed-index` must name.
    format         text not null,
    lean_githash   text not null check (lean_githash ~ '^[0-9a-f]{40}$'),
    -- building: parts are indexed; ready: every part is loaded; superseded: the environment has
    -- an index of another digest, and the rows of this one are being deleted.
    state          text not null default 'building'
                   check (state in ('building', 'ready', 'superseded')),
    parts          integer not null check (parts > 0),
    modules        integer not null check (modules > 0),
    created_at     timestamptz not null default now(),
    ready_at       timestamptz,
    superseded_at  timestamptz
);
create index library_indexes_environment on library_indexes (environment_id, state);

-- A part is claimed with a lease that its worker renews; a worker that stops renewing it loses
-- the part to the next claim, and a run cut off that way uses no attempt for the first
-- `MAX_INTERRUPTIONS` (`qed_core::db::library_index`). A part's rows are written in the one
-- transaction that marks it loaded, fenced by its run, so a part is either loaded whole or not at
-- all.
create table library_index_parts (
    image_sha256     text not null references library_indexes (image_sha256) on delete cascade,
    part             integer not null check (part >= 0),
    modules          text[] not null,
    olean_bytes      bigint not null check (olean_bytes >= 0),
    -- waiting: to run; running: a worker holds the lease; loaded: its rows are in; fault: it
    -- failed `MAX_ATTEMPTS` times and waits for an operator.
    state            text not null default 'waiting'
                     check (state in ('waiting', 'running', 'loaded', 'fault')),
    attempts         integer not null default 0,
    interruptions    integer not null default 0,
    run_id           uuid,
    worker           text,
    lease_expires_at timestamptz,
    run_after        timestamptz not null default now(),
    reason           text,
    seconds          double precision,
    output_bytes     bigint,
    declarations     integer,
    updated_at       timestamptz not null default now(),
    primary key (image_sha256, part)
);
create index library_index_parts_open on library_index_parts (run_after)
    where state in ('waiting', 'running');
