-- Theorem pages moved to readable addresses (0447, #359). The old ones answer 308, but IndexNow
-- hears of a page only when its status, statement or visibility changes (0444). Queue every
-- listed public theorem once, so the sender (docs/seo.md, IndexNow) tells search engines the new
-- canonical address. It sends 10,000 a round; a page already queued keeps its place.
insert into indexnow_queue (theorem_id)
select t.id
from theorems t
join projects p on p.id = t.project_id
where t.visibility = 'public' and p.visibility = 'public' and t.first_verified_at is not null
  and t.status in ('verified', 'conditional')
on conflict (theorem_id) do nothing;
