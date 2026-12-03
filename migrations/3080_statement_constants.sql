-- Search by the constants a statement mentions (`mentions:Real.sin`), apart from the constants
-- its proof uses, and by the axioms a theorem rests on (`axiom:`) (issue 8). Additive only.
--
-- This migration only adds columns and the trigger: its transaction holds the ACCESS EXCLUSIVE
-- lock of `alter table` for a moment. The copy, the indexes and the summary view are in
-- `3081_statement_constants_fill.sql`, whose row and SHARE locks never stop a read, so the site
-- keeps answering while it runs.
--
-- `declarations.statement_constants` holds the constants the declaration's type mentions, as
-- qed-verify read them from the exported type: the names `statement_sha256` covers. NULL means
-- not recorded: declarations written before this migration have none until a run records them
-- again or the `statement_constants` job copies them from a declaration with the same statement
-- hash. An empty list is recorded and means the statement mentions no constant. `uses` keeps the
-- statement's and the proof's constants together, for "Used by".
-- Give up when the locks do not come within 3 s, rather than queue: while `alter table` waits for
-- them, every read of the table waits behind it. The worker then fails to start, and its next
-- start tries again.
set local lock_timeout = '3s';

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
