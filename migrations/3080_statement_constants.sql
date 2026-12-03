-- Search by the constants a statement mentions (`mentions:Real.sin`), apart from the constants
-- its proof uses (issue 8). Additive only: one nullable column, two indexes and one summary view.
--
-- `declarations.statement_constants` holds the constants the declaration's type mentions, as
-- qed-verify read them from the exported type: the names `statement_sha256` covers. NULL means
-- not recorded: declarations written before this migration have none until they are recorded
-- again or the `statement_constants` job fills them from stored data (qed-worker,
-- `backfill::run`). An empty list is recorded and means the statement mentions no constant.
-- `uses` keeps the statement's and the proof's constants together, for "Used by".
alter table declarations add column if not exists statement_constants text[];

-- `mentions:`: every listed constant must be in the statement.
create index if not exists web_declarations_statement_constants
    on declarations using gin (statement_constants);

-- `axiom:`: theorems that rest on an axiom. Rare axioms are the useful ones to ask for, and
-- without an index a rare axiom is a scan of every listed theorem.
create index if not exists web_declarations_axioms on declarations using gin (axioms);

-- Listed theorems per project whose latest declaration has no statement constants recorded:
-- `mentions:` cannot search them, and says how many there are. Refreshed with the other
-- summary views (qed_core::read::stats::VIEWS).
create materialized view if not exists web_statement_constants_stats as
select t.project_id, count(*) as missing
from theorems t
join projects p on p.id = t.project_id
join declarations d on d.id = t.latest_declaration_id
where t.status in ('verified', 'conditional') and t.visibility = 'public' and p.visibility = 'public'
  and d.statement_constants is null
group by t.project_id;
create unique index if not exists web_statement_constants_stats_key
    on web_statement_constants_stats (project_id);
