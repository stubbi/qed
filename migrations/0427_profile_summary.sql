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

-- Per project and UTC day: how many of its listed public results QED first verified that day.
-- The activity grid of a profile sums at most a year of these rows per project.
create materialized view web_project_days as
select t.project_id, (t.first_verified_at at time zone 'UTC')::date as day, count(*)::bigint as n
from theorems t
join projects p on p.id = t.project_id
where t.status in ('verified', 'conditional') and t.visibility = 'public' and p.visibility = 'public'
  and t.first_verified_at is not null
group by 1, 2;
create unique index web_project_days_key on web_project_days (project_id, day);

-- Per project: when a QED run of it last finished with a verdict, passed or failed. A run that
-- failed is a check too, so it moves the date.
create materialized view web_project_checks as
select b.project_id, max(v.finished_at) as checked_at
from verifications v
join builds b on b.id = v.build_id and b.visibility = 'public'
where v.runner = 'qed' and v.visibility = 'public' and v.result in ('pass', 'fail')
group by b.project_id;
create unique index web_project_checks_key on web_project_checks (project_id);

-- The projects an account published itself, without reading every project.
create index web_projects_owner on projects (owner_id) where owner_id is not null;

-- The followers of an owner nobody claimed, newest first, a page at a time. An account's are read
-- through web_follows_identity_recent.
create index web_follows_handle_page on follows (handle, created_at desc, follower_id desc)
    where identity_id is null;

-- Views: the worker only reads them, and the site refreshes them (migrations/0401_access_roles.sql).
revoke insert, update, delete on web_project_usage, web_project_days, web_project_checks
    from qed_worker_access;
do $$
begin
    if current_setting('server_version_num')::int >= 170000 then
        execute 'grant maintain on web_project_usage, web_project_days, web_project_checks
                 to qed_web_access';
    end if;
end
$$;
