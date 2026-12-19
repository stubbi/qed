-- How often a library replay root's run was cut off without a record for a reason outside the
-- root: its worker stopped renewing the lease and the next took it over, or the cluster had no
-- room for a step's retry with more memory (ADR 0048, decision 4). The first ones use no attempt.
-- Additive: a column with a constant default, which Postgres adds without rewriting the table.
alter table library_replays
    add column interruptions integer not null default 0 check (interruptions >= 0);
