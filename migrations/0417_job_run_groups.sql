-- Pair groups (ADR 0046). Columns only: each is added without a table rewrite, so the lock this
-- statement takes on `jobs` ends at once. The backfill and the indexes follow in 0418 to 0420,
-- so that no read of `jobs` waits for them.
--
-- run_group: the group a running member belongs to. A group run holds one volume and counts as
-- one run against the cluster's room, however many members it has. A claim of a job alone
-- clears it.
-- group_owner, group_environment: the group key of a job that may join a group, the account and
-- the environment of a private statement pair sent in a verification batch, set when the batch is
-- accepted. Null for every other job.
-- alone_only: a job that left a group before its verdict runs alone from then on and never joins
-- a group again.
alter table jobs
    add column run_group uuid,
    add column group_owner uuid,
    add column group_environment text,
    add column alone_only boolean not null default false;
