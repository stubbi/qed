-- What the signed-in home reads (crates/qed-web/src/pages/feed.rs): the runs of an account's own
-- projects, and people to follow by their verified results. Each read stays inside one project or
-- walks one index, so a request never grows with the size of QED.

-- Per GitHub owner: its verified results, summed over its public projects from web_project_stats,
-- and the top-level field of its largest project. Refreshed after web_project_stats
-- (crates/qed-core/src/read/stats.rs, VIEWS). People to follow walk it largest first.
create materialized view web_owner_stats as
select split_part(p.repo_key, '/', 2) as login,
       sum(s.verified)::bigint as verified,
       (array_agg(split_part(p.fields[1], '/', 1) order by s.verified desc, p.slug)
            filter (where cardinality(p.fields) > 0))[1] as field
from projects p
join web_project_stats s on s.project_id = p.id
where p.visibility = 'public' and p.repo_key like 'github.com/%'
group by 1;
create unique index web_owner_stats_key on web_owner_stats (login);
create index web_owner_stats_verified on web_owner_stats (verified desc, login);

-- A project's newest builds, so that its recent runs are read from a few builds, not all of them.
create index web_builds_project_recent on builds (project_id, created_at desc);
-- A build's newest runs. A build is checked again on every sweep, so its runs grow over time.
create index web_verifications_build_recent on verifications (build_id, finished_at desc);

-- A project's newest candidates, for the runs recorded against a candidate (pairs, QED projects),
-- and the ones waiting for or in a run, without reading the many that are neither.
create index web_candidates_project_recent on candidates (project_id, updated_at desc)
    where project_id is not null;
create index web_candidates_project_waiting on candidates (project_id, updated_at desc)
    where state in ('queued', 'running');

-- Views: the worker only reads them, and the site refreshes them (migrations/0401_access_roles.sql).
revoke insert, update, delete on web_owner_stats from qed_worker_access;
do $$
begin
    if current_setting('server_version_num')::int >= 170000 then
        execute 'grant maintain on web_owner_stats to qed_web_access';
    end if;
end
$$;
