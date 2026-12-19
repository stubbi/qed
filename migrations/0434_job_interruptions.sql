-- How often a job's run was cut off because its worker stopped: killed, so that the lease ran out,
-- or told to stop (a deploy, SIGTERM), so that it put the job back. Such a run says nothing about
-- the job. The first `jobs::MAX_INTERRUPTIONS` lease expiries of a job use no attempt; a stop the
-- worker was told of never uses one (docs/verification.md, "When the worker stops").
-- Additive: a column with a constant default, which Postgres adds without rewriting the table. The
-- check is added `not valid`, so the migration does not scan `jobs` under its lock; every existing
-- row holds the default.
alter table jobs add column interruptions integer not null default 0;
alter table jobs add constraint jobs_interruptions_check check (interruptions >= 0) not valid;

-- A queued job whose last run ended when its worker stopped renewing the lease used an attempt for
-- that run. The run was an interruption: give its attempt back and count it, so that the job has
-- the attempts it would have had and may join a pair group again (ADR 0046). The causes of earlier
-- runs are not recorded, so only the last one is given back. No verdict, run or candidate changes.
update jobs set attempts = attempts - 1, interruptions = 1
where state = 'queued' and attempts > 0
  and last_error = 'the worker stopped renewing its lease';
