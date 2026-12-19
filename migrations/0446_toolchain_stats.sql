-- Per Lean toolchain: the public theorems listed as verified or conditional, and the newest
-- finished QED run. The toolchains page reads this instead of counting every theorem on each
-- request (ADR 0052). A verification belongs to the environment it names, else its build's, as
-- on the theorem page. Derived from the registry; it holds no verdict and can be rebuilt.
--
-- Neither column reads an attestation: production refuses a database with fixture runs
-- (read/registry.rs), so there is nothing to filter out. `last_run` is one grouped max over the
-- narrow columns of verifications, as `web_project_checks` is, folded by environment before the
-- join to toolchains.
create materialized view web_toolchain_stats as
select e.toolchain,
       coalesce(l.listed, 0) as listed,
       r.last_run
from (select distinct toolchain from environments) e
left join (
    select e2.toolchain, count(*) as listed
    from theorems t
    join projects p on p.id = t.project_id and p.visibility = 'public'
    join verifications v on v.id = t.latest_verification_id
    join builds b on b.id = v.build_id
    join environments e2 on e2.id = coalesce(v.environment_id, b.environment_id)
    where t.status in ('verified', 'conditional') and t.visibility = 'public'
    group by e2.toolchain
) l on l.toolchain = e.toolchain
left join (
    select e3.toolchain, max(per_env.last_run) as last_run
    from (
        select coalesce(v.environment_id, b3.environment_id) as environment_id,
               max(v.finished_at) as last_run
        from verifications v
        left join builds b3 on b3.id = v.build_id
        where v.runner = 'qed'
        group by 1
    ) per_env
    join environments e3 on e3.id = per_env.environment_id
    group by e3.toolchain
) r on r.toolchain = e.toolchain;
create unique index web_toolchain_stats_key on web_toolchain_stats (toolchain);

-- A view: the worker only reads it, and the site refreshes it (migrations/0401_access_roles.sql).
revoke insert, update, delete on web_toolchain_stats from qed_worker_access;
do $$
begin
    if current_setting('server_version_num')::int >= 170000 then
        execute 'grant maintain on web_toolchain_stats to qed_web_access';
    end if;
end
$$;
