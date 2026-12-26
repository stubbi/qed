-- One row per declaration of a library image that a proof can name (ADR 0057, decision 2;
-- docs/library-index.md, "Rows"). Key paths are `text[]` in the format of
-- `qed_core::search::keys`. The head indexes serve ADR 0057's Work 4: a goal's candidates are the
-- rows whose conclusion, or a side of whose `=` or `↔`, has the head of the goal or of one of its
-- subterms.
create table library_index_decls (
    image_sha256         text not null references library_indexes (image_sha256) on delete cascade,
    name                 text not null,
    module               text not null,
    basis                text not null check (basis in ('given', 'replayed')),
    kind                 text not null,
    type_text            text,
    signature            text,
    head                 text,
    keys                 text[],
    conclusion_constants text[],
    relation             text check (relation in ('eq', 'iff')),
    lhs_head             text,
    lhs_keys             text[],
    lhs_constants        text[],
    rhs_head             text,
    rhs_keys             text[],
    rhs_constants        text[],
    constants            text[] not null,
    explicit_binders     integer,
    explicit_hypotheses  integer,
    axioms               text[] not null,
    -- Axioms beyond `propext`, `Classical.choice` and `Quot.sound`: kept and marked; Work 4
    -- leaves such rows out by default.
    nonstandard_axioms   boolean not null,
    instance_class       text,
    instance_priority    bigint,
    simp                 boolean not null,
    deprecated           boolean not null,
    deprecated_by        text,
    truncated            boolean not null,
    primary key (image_sha256, name)
);
create index library_index_decls_head on library_index_decls (image_sha256, head)
    where head is not null;
create index library_index_decls_lhs_head on library_index_decls (image_sha256, lhs_head)
    where lhs_head is not null;
create index library_index_decls_rhs_head on library_index_decls (image_sha256, rhs_head)
    where rhs_head is not null;
create index library_index_decls_module on library_index_decls (image_sha256, module);
