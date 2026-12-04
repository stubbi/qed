-- "Has this been proved already?" by shape: the MD5 of each declaration's statement shape
-- (qed_core::read::statement::shape), so that `theorem t (n : ℕ) : n + 0 = n` finds a stored
-- `∀ (n : Nat), n + 0 = n` with one index lookup, whatever words the statement has. A statement
-- that is the negation of another (`¬∀ (n : Nat), n = 0`) also stores the shape it negates, so a
-- disproof is found by the statement it refutes.
--
-- Shapes are computed in Rust, so qed-web fills them (qed_core::read::shapes): the trigger below
-- queues every declaration a theorem comes to point at, and qed-web computes the queued ones. The
-- table is derived from `declarations.type_text`, holds no verdict, and can be rebuilt from it.
create table if not exists statement_shapes (
    declaration_id uuid primary key references declarations(id) on delete cascade,
    -- qed_core::read::shapes::VERSION that computed the row; a newer one recomputes older rows.
    version     smallint not null default 0,
    pending     boolean  not null default true,
    shape_md5   text,
    negates_md5 text
);
create index if not exists statement_shapes_shape on statement_shapes (shape_md5)
    where shape_md5 is not null;
create index if not exists statement_shapes_negates on statement_shapes (negates_md5)
    where negates_md5 is not null;
create index if not exists statement_shapes_pending on statement_shapes (declaration_id)
    where pending;

create or replace function statement_shapes_queue() returns trigger language plpgsql as $$
begin
    if new.latest_declaration_id is not null then
        insert into statement_shapes (declaration_id) values (new.latest_declaration_id)
        on conflict (declaration_id) do nothing;
    end if;
    return new;
end
$$;

drop trigger if exists statement_shapes_queue on theorems;
create trigger statement_shapes_queue
    after insert or update of latest_declaration_id on theorems
    for each row execute function statement_shapes_queue();

insert into statement_shapes (declaration_id)
select distinct latest_declaration_id from theorems where latest_declaration_id is not null
on conflict (declaration_id) do nothing;
