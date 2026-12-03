-- The copy, the indexes and the summary of migration 3080 (issue 8). Apart from 3080 so that
-- the ACCESS EXCLUSIVE lock of its `alter table` ends before the update of every theorem: rows
-- the update locks, and the SHARE lock of each index build, hold up writes and never a read.

-- Axioms are recorded for every declaration; copy them for the theorems that exist now.
update theorems t set axioms = d.axioms
from declarations d where d.id = t.latest_declaration_id and t.axioms is distinct from d.axioms;

-- Partial on listed, public theorems: the predicates every search writes literally.
create index if not exists web_theorems_statement_constants on theorems using gin (statement_constants)
    where status in ('verified', 'conditional') and visibility = 'public';
create index if not exists web_theorems_axioms on theorems using gin (axioms)
    where status in ('verified', 'conditional') and visibility = 'public';
-- Listed theorems whose statement constants are not recorded, by run: the re-verification sweep
-- and the summary below read them.
create index if not exists web_theorems_constants_missing on theorems (latest_verification_id)
    where statement_constants is null and status in ('verified', 'conditional') and visibility = 'public';

-- Listed theorems per project whose statement constants are not recorded: `mentions:` cannot
-- search them, and says how many there are. Refreshed with the other summary views
-- (qed_core::read::stats::VIEWS).
create materialized view if not exists web_statement_constants_stats as
select t.project_id, count(*) as missing
from theorems t
join projects p on p.id = t.project_id
where t.status in ('verified', 'conditional') and t.visibility = 'public' and p.visibility = 'public'
  and t.statement_constants is null
group by t.project_id;
create unique index if not exists web_statement_constants_stats_key
    on web_statement_constants_stats (project_id);
