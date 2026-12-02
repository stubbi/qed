-- Indexes and summary views for a registry of millions of theorems. Additive only: no table,
-- column or row of the registry is changed.
--
-- The partial indexes repeat the listed statuses literally, as the queries in
-- crates/qed-core/src/read do, so the planner can match them in generic plans too.
-- Names are compared with collation "C" so that `Nat.` ranges and keyset pages order by bytes
-- whatever the database's default collation is.

-- Sitemap shards read ranges of listed theorems in id order.
create index if not exists web_theorems_listed_id on theorems (id)
    where status in ('verified', 'conditional');
-- Newest first: the home page, feeds, field pages and the API list.
create index if not exists web_theorems_listed_recent
    on theorems (last_verified_at desc nulls last, id desc)
    where status in ('verified', 'conditional');
create index if not exists web_theorems_project_recent
    on theorems (project_id, last_verified_at desc nulls last, id desc)
    where status in ('verified', 'conditional');
-- By name in a project (namespaces, jump to a name) and across projects (exact names, prefixes).
create index if not exists web_theorems_project_name
    on theorems (project_id, (name collate "C"))
    where status in ('verified', 'conditional');
create index if not exists web_theorems_name_c
    on theorems ((name collate "C"))
    where status in ('verified', 'conditional');
-- A module's theorems: declarations by module, then the theorem that points at each.
create index if not exists web_theorems_latest_declaration on theorems (latest_declaration_id);
-- "Has this been proved already?" by statement text: the MD5 of the statement with its leading
-- colon removed and whitespace collapsed, as qed_core::read::search::find_statement computes it.
create index if not exists web_declarations_statement_key
    on declarations (md5(regexp_replace(trim(leading ': ' from trim(type_text)), '\s+', ' ', 'g')));

-- Summaries the site shows on every list. qed-web refreshes them concurrently every few minutes
-- (qed_core::read::stats::refresh); each has the unique index a concurrent refresh needs.
create materialized view if not exists web_project_stats as
select t.project_id,
       count(*) filter (where t.status = 'verified') as verified,
       count(*) filter (where t.status = 'conditional') as conditional,
       min(t.first_verified_at) as first_verified_at,
       max(t.last_verified_at) as last_verified_at
from theorems t
where t.status in ('verified', 'conditional')
group by t.project_id;
create unique index if not exists web_project_stats_key on web_project_stats (project_id);

-- Each field and each top-level field, counting a theorem once per field.
create materialized view if not exists web_field_stats as
select f.field, count(*) as theorems
from theorems t
cross join lateral (
    select g from unnest(t.fields) g
    union
    select split_part(g, '/', 1) from unnest(t.fields) g
) as f(field)
where t.status in ('verified', 'conditional')
group by f.field;
create unique index if not exists web_field_stats_key on web_field_stats (field);

-- Namespaces of each project to depth 4: `Nat`, `Nat.Prime`, ...
create materialized view if not exists web_namespace_stats as
select t.project_id, n.depth,
       array_to_string((string_to_array(t.name, '.'))[1:n.depth], '.') as namespace,
       count(*) as theorems
from theorems t
cross join lateral generate_series(1, least(cardinality(string_to_array(t.name, '.')) - 1, 4)) as n(depth)
where t.status in ('verified', 'conditional')
group by 1, 2, 3;
create unique index if not exists web_namespace_stats_key on web_namespace_stats (project_id, namespace);
create index if not exists web_namespace_stats_depth on web_namespace_stats (project_id, depth, theorems desc);

-- Modules of each project with their listed theorems.
create materialized view if not exists web_module_stats as
select t.project_id, d.module, count(*) as theorems
from theorems t
join declarations d on d.id = t.latest_declaration_id
where t.status in ('verified', 'conditional') and d.module is not null
group by 1, 2;
create unique index if not exists web_module_stats_key on web_module_stats (project_id, module);

-- Candidates per source and state.
create materialized view if not exists web_candidate_stats as
select source_id, state, count(*) as candidates
from candidates
group by 1, 2;
create unique index if not exists web_candidate_stats_key on web_candidate_stats (source_id, state);

-- Registry-wide counts and when the summaries were computed. One row.
create materialized view if not exists web_registry_stats as
select 1 as id,
       (select count(*) from verifications) as verifications,
       (select count(*) from log_entries) as log_entries,
       now() as refreshed_at;
create unique index if not exists web_registry_stats_key on web_registry_stats (id);
