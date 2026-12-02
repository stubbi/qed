-- The summary views count public rows only (the engine's migration 0002 added `visibility`). A
-- private theorem, project, candidate or verification is in the log by its hashes and nowhere else.
-- The views are derived data: dropping and recreating them loses nothing, and qed-web refreshes
-- them concurrently, which needs each unique index.

drop materialized view if exists web_project_stats;
create materialized view web_project_stats as
select t.project_id,
       count(*) filter (where t.status = 'verified') as verified,
       count(*) filter (where t.status = 'conditional') as conditional,
       min(t.first_verified_at) as first_verified_at,
       max(t.last_verified_at) as last_verified_at
from theorems t
join projects p on p.id = t.project_id
where t.status in ('verified', 'conditional') and t.visibility = 'public' and p.visibility = 'public'
group by t.project_id;
create unique index web_project_stats_key on web_project_stats (project_id);

drop materialized view if exists web_field_stats;
create materialized view web_field_stats as
select f.field, count(*) as theorems
from theorems t
join projects p on p.id = t.project_id
cross join lateral (
    select g from unnest(t.fields) g
    union
    select split_part(g, '/', 1) from unnest(t.fields) g
) as f(field)
where t.status in ('verified', 'conditional') and t.visibility = 'public' and p.visibility = 'public'
group by f.field;
create unique index web_field_stats_key on web_field_stats (field);

drop materialized view if exists web_namespace_stats;
create materialized view web_namespace_stats as
select t.project_id, n.depth,
       array_to_string((string_to_array(t.name, '.'))[1:n.depth], '.') as namespace,
       count(*) as theorems
from theorems t
join projects p on p.id = t.project_id
cross join lateral generate_series(1, least(cardinality(string_to_array(t.name, '.')) - 1, 4)) as n(depth)
where t.status in ('verified', 'conditional') and t.visibility = 'public' and p.visibility = 'public'
group by 1, 2, 3;
create unique index web_namespace_stats_key on web_namespace_stats (project_id, namespace);
create index web_namespace_stats_depth on web_namespace_stats (project_id, depth, theorems desc);

drop materialized view if exists web_module_stats;
create materialized view web_module_stats as
select t.project_id, d.module, count(*) as theorems
from theorems t
join projects p on p.id = t.project_id
join declarations d on d.id = t.latest_declaration_id
where t.status in ('verified', 'conditional') and t.visibility = 'public' and p.visibility = 'public'
  and d.module is not null
group by 1, 2;
create unique index web_module_stats_key on web_module_stats (project_id, module);

drop materialized view if exists web_candidate_stats;
create materialized view web_candidate_stats as
select source_id, state, count(*) as candidates
from candidates
where visibility = 'public'
group by 1, 2;
create unique index web_candidate_stats_key on web_candidate_stats (source_id, state);

-- The log counts every entry, private ones included: the public log holds their hashes.
drop materialized view if exists web_registry_stats;
create materialized view web_registry_stats as
select 1 as id,
       (select count(*) from verifications where visibility = 'public') as verifications,
       (select count(*) from log_entries) as log_entries,
       now() as refreshed_at;
create unique index web_registry_stats_key on web_registry_stats (id);
