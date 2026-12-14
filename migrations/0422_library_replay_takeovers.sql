-- How often a library replay root was taken over because its worker stopped renewing the lease
-- (ADR 0048, decision 4). The first takeovers use no attempt: the stopped run ended without a
-- record, so it says nothing about the root. Additive: a column with a constant default, which
-- Postgres adds without rewriting the table.
alter table library_replays
    add column takeovers integer not null default 0 check (takeovers >= 0);
