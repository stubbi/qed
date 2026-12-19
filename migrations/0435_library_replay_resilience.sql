-- The replay of a library image keeps going on its own and says where it stands (ADR 0048,
-- amended 19 Dec 2026, decisions 8 to 10). Additive: two columns and two new tables.
--
-- `created_at`: when the root's row was first written. The worker reads the replay's start from
-- it (`started_at` changes with every claim). Rows that exist before this migration get the time
-- it ran. `room_waits`: how often the root was put back since its last record because the cluster
-- had no room for it; each wait doubles the next one, from a minute up to fifteen. Both columns
-- have constant defaults, so Postgres adds them without rewriting the table.
alter table library_replays
    add column created_at timestamptz not null default now(),
    add column room_waits integer not null default 0 check (room_waits >= 0);

-- A root of several targets that ran out of memory or time with all it could use is replaced in
-- the plan by its two halves (`qed_verify::library_replay::halves`), which the worker computes
-- again from the root. One row per split root; writing it again changes nothing. The root's own
-- row stays, a fault, and a set covers its modules through the halves that pass.
create table library_replay_splits (
    image_sha256    text not null,
    kernels_sha256  text not null,
    root            text not null,
    modules_sha256  text not null,
    reason          text not null check (length(reason) between 1 and 4000),
    created_at      timestamptz not null default now(),
    primary key (image_sha256, kernels_sha256, root, modules_sha256),
    foreign key (image_sha256, kernels_sha256, root, modules_sha256)
        references library_replays (image_sha256, kernels_sha256, root, modules_sha256)
);
-- A split is evidence of how the set was reached: the worker appends and never changes one.
revoke update, delete on library_replay_splits from qed_worker_access;

-- What the worker plans for the image under one key, written on each pass of its replay loop, so
-- that `GET /api/v1/status` shows what only the worker knows: how many roots the plan has, what
-- the replay waits for, which roots are stuck, and the settings it runs with.
create table library_replay_plans (
    image_sha256      text not null check (image_sha256 ~ '^[0-9a-f]{64}$'),
    kernels_sha256    text not null check (kernels_sha256 ~ '^[0-9a-f]{64}$'),
    environment_id    text not null references environments(id),
    mode              text not null check (mode in ('per-module', 'shared')),
    modules_per_root  integer not null check (modules_per_root > 0),
    -- Roots the worker runs at once (`QED_LIBRARY_REPLAY_RUNS`).
    runs              integer not null check (runs > 0),
    -- The most a root's step may use on its first, second and third attempt
    -- (`QED_LIBRARY_REPLAY_MEMORY`).
    memory_bytes      bigint[] not null check (cardinality(memory_bytes) between 1 and 3),
    modules           integer not null check (modules > 0),
    -- Roots of the plan with every split root replaced by its halves, how many were split, and
    -- how many have neither passed nor failed nor stuck.
    roots             integer not null check (roots >= 0),
    split             integer not null check (split >= 0),
    left_roots        integer not null check (left_roots >= 0),
    -- Roots that faulted for good and cannot be split: [{"root", "modules_sha256", "why"}].
    stuck             jsonb not null check (jsonb_typeof(stuck) = 'array'),
    -- pending: roots are left and the environment's verify jobs wait for the set. stalled: roots
    -- are left, but none ended for six hours, so the jobs no longer wait. stuck: a root faulted
    -- for good and no set can be sealed under this key; the other roots still run. failed: a root
    -- was rejected. sealed: a set covers the image.
    state             text not null
        check (state in ('pending', 'stalled', 'stuck', 'failed', 'sealed')),
    -- The first root's row and the last root that ended with a record.
    started_at        timestamptz,
    progress_at       timestamptz,
    updated_at        timestamptz not null default now(),
    primary key (image_sha256, kernels_sha256)
);
