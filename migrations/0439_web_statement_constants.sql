-- The structural lane of search (qed_core::read::constants): the constants each statement's type
-- names, from its printed type and its exported uses, so that a query that writes `IsClosed` and
-- `⁻¹'` finds and ranks the statements about `IsClosed` and `Set.preimage` whatever words they
-- have. Computed in Rust with the shapes (qed_core::read::shapes, VERSION 5), which queue every
-- older row again. Additive and derived: the column holds no verdict and can be rebuilt from
-- `declarations`.
alter table statement_shapes add column if not exists constants text[];
create index if not exists statement_shapes_constants on statement_shapes using gin (constants);

-- How many listed public theorems name each constant in their statement, and the constant's last
-- part in lower case (`Nat.Prime` gives `prime`), so a query's `Prime` or `prime` resolves to it.
-- A constant few statements name weighs more in a query. Refreshed with web_usage_stats
-- (qed_core::read::stats, SLOW_VIEWS).
create materialized view if not exists web_search_constants as
select c.name,
       lower(regexp_replace(c.name, '^.*\.', '')) as last,
       count(*)::int as n
from theorems t
join projects p on p.id = t.project_id
join statement_shapes s on s.declaration_id = t.latest_declaration_id
cross join lateral unnest(s.constants) as c(name)
where t.status in ('verified', 'conditional') and t.visibility = 'public'
  and p.visibility = 'public'
group by c.name;
create unique index if not exists web_search_constants_key on web_search_constants (name);
create index if not exists web_search_constants_last on web_search_constants (last);
-- The most common constant's count, which a query's weights divide (constants::resolve).
create index if not exists web_search_constants_n on web_search_constants (n desc);

-- Views: the worker only reads them, and the site refreshes them (migrations/0401_access_roles.sql).
revoke insert, update, delete on web_search_constants from qed_worker_access;
do $$
begin
    if current_setting('server_version_num')::int >= 170000 then
        execute 'grant maintain on web_search_constants to qed_web_access';
    end if;
end
$$;
