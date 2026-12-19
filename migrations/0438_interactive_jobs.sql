-- The verify job that ended last decides whether batch work takes the next claim
-- (`jobs::BATCH_TURN`), in one backward read of this index. A plain build in the migration's
-- transaction, as `jobs_running_group` (0419): it holds SHARE on `jobs`, so writes wait for it
-- while reads go on. It comes first, so the migration takes that lock before any row lock of the
-- update below, and a draft sent meanwhile waits for the migration instead of deadlocking with it.
create index if not exists jobs_verify_ended on jobs (finished_at) include (priority)
    where kind = 'verify' and state in ('done', 'failed') and finished_at is not null;

-- Verify jobs that a person waits for at the screen are queued at `jobs::INTERACTIVE_PRIORITY`
-- (-100), ahead of batch work (docs/verification.md, "Interactive checks"). Before, course checks
-- were queued at 300, behind every ready registry job, and drafts from the workspace, the API and
-- MCP at 100. Move the ones still queued ahead once: the jobs `native::enqueue` queued, which say
-- `via: native`, and course checks, which say `course: true`. Another job of a draft, such as the
-- fault sweep's, stays batch work until someone sends the draft again, as do running and ended
-- jobs. Idempotent: a job already below zero is left alone. Only queued verify jobs are read,
-- about 7,900 in production, nearly all of them registry and batch work that keeps its priority.
-- No verdict, run or candidate changes.
update jobs set priority = -100, updated_at = now()
where state = 'queued' and kind = 'verify' and priority >= 0
  and (payload->>'via' = 'native' or payload @> '{"course": true}');
