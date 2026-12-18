-- The numbers and the most used results of a profile (crates/qed-core/src/read/owners.rs), read
-- per project so that a page never sums over an account's results.

-- Per project: how many uses the project's listed results have from other listed results, and
-- its six most used results with their uses. Derived from web_usage_stats, after which it is refreshed
-- (crates/qed-core/src/read/stats.rs, SLOW_VIEWS).
create materialized view web_project_usage as
select t.project_id,
       sum(u.used_by)::bigint as uses,
       (array_agg(t.id order by u.used_by desc, t.name, t.id))[1:6] as most_used,
       (array_agg(u.used_by order by u.used_by desc, t.name, t.id))[1:6] as most_used_by
from theorems t
join projects p on p.id = t.project_id
join web_usage_stats u on u.name = t.name
where t.status in ('verified', 'conditional') and t.visibility = 'public' and p.visibility = 'public'
group by t.project_id;
create unique index web_project_usage_key on web_project_usage (project_id);

-- The projects an account published itself, without reading every project.
create index web_projects_owner on projects (owner_id) where owner_id is not null;

-- A view: the worker only reads it, and the site refreshes it (migrations/0401_access_roles.sql).
revoke insert, update, delete on web_project_usage from qed_worker_access;
do $$
begin
    if current_setting('server_version_num')::int >= 170000 then
        execute 'grant maintain on web_project_usage to qed_web_access';
    end if;
end
$$;
