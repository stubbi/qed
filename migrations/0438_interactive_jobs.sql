-- Verify jobs that a person waits for at the screen are queued at `jobs::INTERACTIVE_PRIORITY`
-- (-100), ahead of batch work (docs/verification.md, "Interactive checks"). Before, course checks
-- were queued at 300, behind every ready registry job, and drafts from the workspace, the API and
-- MCP at 100. Move the ones still queued ahead once: the jobs `native::enqueue` queued, which say
-- `via: native`, and course checks, which say `course: true`. A sweep's or a retry's job of the
-- same draft names no `via` and stays batch work, as do running and ended jobs.
-- Idempotent: a job already below zero is left alone. Only queued rows change; `jobs` held about
-- 11,500 rows in production, a few hundred of them queued. No verdict, run or candidate changes.
update jobs set priority = -100, updated_at = now()
where state = 'queued' and kind = 'verify' and priority >= 0
  and (payload->>'via' = 'native' or payload @> '{"course": true}');
