-- "Has this been proved already?" keeps binder types in a statement's shape (shapes::VERSION 2),
-- so `∃ n : Int, n + 1 = 0` and `¬∃ (n : Nat), n + 1 = 0` no longer meet. Lean prints some binders
-- without their type (`∃ n, n > 5`), and people leave types out (`∀ n, n + 0 = n`), so each row also
-- stores the MD5 of the shape with every binder type left out, and of the statement it negates. A
-- lookup by these finds candidates; qed-web then compares their binder types in Rust
-- (qed_core::read::statement::compare). The rows stay derived from `declarations.type_text`.
alter table statement_shapes add column if not exists loose_md5 text;
alter table statement_shapes add column if not exists negates_loose_md5 text;
create index if not exists statement_shapes_loose on statement_shapes (loose_md5)
    where loose_md5 is not null;
create index if not exists statement_shapes_negates_loose on statement_shapes (negates_loose_md5)
    where negates_loose_md5 is not null;
