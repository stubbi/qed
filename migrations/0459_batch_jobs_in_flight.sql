-- The batch jobs in flight, for the limit in flight of a verification client. Before it accepts a
-- batch, `submit` counts the account's batch items whose jobs are queued or running
-- (`verification_batches::ACTIVE`). It used to join every item the account had ever sent to its
-- job, so the read grew with the account's history: 66,260 items for one benchmark run. This index
-- holds only the batch jobs that are queued or running, at most the in-flight limits of the
-- granted accounts together, and the count starts from it.
--
-- Every batch job has carried `"via": "verification-batch"` in its payload since batches began
-- (0315), and the only later writes to a job's payload add keys to it. Both `state` and `payload`
-- are already in other indexes of `jobs`, so the index costs no update that was HOT before.
--
-- A plain build in the migration's transaction, as in 0419 and 0448: `create index concurrently`
-- waits for every transaction with an older snapshot, and a second `qed-worker migrate` waiting
-- for the migrator's advisory lock is one, so the two would deadlock. The build reads `jobs` once
-- and holds SHARE on it meanwhile, so job writes wait and reads go on (0419: 71 ms with 366,260
-- jobs). A lock not granted in 5 s fails the migration rather than queueing claims behind it.
set local lock_timeout = '5s';
create index jobs_verification_batch_in_flight on jobs (id)
    where state in ('queued', 'running') and payload->>'via' = 'verification-batch';
