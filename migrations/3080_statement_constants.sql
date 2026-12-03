-- Search by the constants a statement mentions (`mentions:Real.sin`), apart from the constants
-- its proof uses, and by the axioms a theorem rests on (`axiom:`) (issue 8). Additive only.
--
-- `declarations.statement_constants` holds the constants the declaration's type mentions, as
-- qed-verify read them from the exported type: the names `statement_sha256` covers. NULL means
-- not recorded: declarations written before this migration have none until a run records them
-- again or the `statement_constants` job copies them from a declaration with the same statement
-- hash. An empty list is recorded and means the statement mentions no constant. `uses` keeps the
-- statement's and the proof's constants together, for "Used by".
alter table declarations add column if not exists statement_constants text[];

-- Searches read a copy on each theorem, taken from its latest declaration, so that one table's
-- indexes serve a filter together with words, a project, a status and the date order, and the
-- indexes grow with the theorems, not with the runs (docs/web.md, "At millions of theorems").
alter table theorems add column if not exists statement_constants text[];
alter table theorems add column if not exists axioms text[];

create or replace function theorems_copy_declaration() returns trigger language plpgsql as $$
begin
    select d.statement_constants, d.axioms into new.statement_constants, new.axioms
    from declarations d where d.id = new.latest_declaration_id;
    return new;
end
$$;

drop trigger if exists theorems_copy_declaration on theorems;
create trigger theorems_copy_declaration
    before insert or update of latest_declaration_id on theorems
    for each row execute function theorems_copy_declaration();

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
