-- Verify jobs that a person waits for at the screen are queued at `jobs::INTERACTIVE_PRIORITY`
-- (-100), ahead of batch work (docs/verification.md, "Interactive checks"). Before, course checks
-- were queued at 300, behind every ready registry job, and drafts from the workspace, the API and
-- MCP at 100. Move the ones still queued ahead once: the jobs `native::enqueue` queued, which say
-- `via: native`; course checks, which say `course: true`; and any other verify job of a draft or
-- reference that an open learner check waits for, such as one the fault sweep queued. Other jobs
-- of a draft nobody waits for stay batch work, as do running and ended jobs.
-- Idempotent: a job already below zero is left alone. Only queued verify jobs are read, about
-- 7,900 in production, nearly all of them registry and batch work that keeps its priority; the
-- open learner checks are few. No verdict, run or candidate changes.
update jobs j set priority = -100, updated_at = now()
where j.state = 'queued' and j.kind = 'verify' and j.priority >= 0
  and (j.payload->>'via' = 'native' or j.payload @> '{"course": true}'
       or exists (select 1 from learner_checks lc
                  where lc.settled_at is null
                    and j.payload->>'candidate' in (lc.candidate_id::text, lc.reference_id::text)));

-- The verify job that ended last decides whether batch work takes the next claim
-- (`jobs::BATCH_TURN`), in one backward read of this index. A plain build in the migration's
-- transaction, as `jobs_running_group` (0419): it holds SHARE on `jobs`, so writes wait for it
-- while reads go on.
create index if not exists jobs_verify_ended on jobs (finished_at) include (priority)
    where kind = 'verify' and state in ('done', 'failed') and finished_at is not null;
