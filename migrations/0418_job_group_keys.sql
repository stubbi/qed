-- The group keys of the verify jobs that were queued before 0417 (ADR 0046). The statement locks
-- only those jobs' rows, which claims skip, and reads each candidate's payload once.
update jobs j set group_owner = k.owner_id, group_environment = k.environment
from (
    select i.job_id, c.owner_id, p.environment
    from jobs q
    join verification_batch_items i on i.job_id = q.id
    join candidates c on c.id = i.candidate_id
    cross join lateral jsonb_to_record(c.payload) as p(environment text, spec jsonb)
    where q.state = 'queued' and q.kind = 'verify'
      and c.visibility = 'private' and c.owner_id is not null
      and p.environment is not null
      and p.spec->>'kind' = 'pair'
      and coalesce(p.spec->>'style', 'statement') = 'statement'
) k
where j.id = k.job_id and j.state = 'queued';
