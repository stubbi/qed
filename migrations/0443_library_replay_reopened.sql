-- A root of a library replay that faulted for want of memory on each of its attempts, and cannot
-- be split, runs once more when the most memory an attempt may have (`QED_LIBRARY_REPLAY_MEMORY`)
-- rises above what its last attempt had (ADR 0048, amended 19 Dec 2026, decision 4). `reopened`
-- counts those extra attempts: a root may be claimed while `attempts < 3 + reopened`. Additive,
-- with a constant default, so Postgres adds it without rewriting the table.
alter table library_replays
    add column reopened integer not null default 0 check (reopened >= 0);
