-- A root of a library replay that faulted for want of memory on each of its attempts, and cannot
-- be split, runs once more when the most memory an attempt may have (`QED_LIBRARY_REPLAY_MEMORY`)
-- rises above what its last attempt had (ADR 0048, amended 19 Dec 2026, decision 11). `reopened`
-- counts those extra attempts: a root may be claimed while `attempts < 3 + reopened`.
-- `reopened_from_bytes` is the memory of the attempt after which the root was last given one
-- more: an extra attempt runs only on a worker whose attempts may have more than that, so that a
-- worker under the old setting cannot use it up. Additive, with constant defaults, so Postgres
-- adds both without rewriting the table.
alter table library_replays
    add column reopened integer not null default 0 check (reopened >= 0),
    add column reopened_from_bytes bigint check (reopened_from_bytes > 0);
