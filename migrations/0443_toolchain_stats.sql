-- Per Lean toolchain: the public theorems listed as verified or conditional, and the newest
-- finished QED run. The toolchains page reads this instead of counting every theorem on each
-- request (ADR 0052). A verification belongs to the environment it names, else its build's, as
-- on the theorem page. Fixture runs count in neither column. Derived from the registry; it holds no verdict and can be rebuilt.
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
      and coalesce(v.attestation->>'fixture', 'false') <> 'true'
    group by e2.toolchain
) l on l.toolchain = e.toolchain
left join (
    select e3.toolchain, max(v.finished_at) as last_run
    from verifications v
    left join builds b3 on b3.id = v.build_id
    join environments e3 on e3.id = coalesce(v.environment_id, b3.environment_id)
    where v.runner = 'qed' and coalesce(v.attestation->>'fixture', 'false') <> 'true'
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
