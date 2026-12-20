-- The tactic and notation syntax each module of a library image declares (ADR 0057, decision 2):
-- the parsers it adds to a syntax category, with the tokens they read. `find_imports` answers a
-- tactic or notation from it (docs/library-index.md).
create table library_index_syntax (
    image_sha256 text not null references library_indexes (image_sha256) on delete cascade,
    module       text not null,
    name         text not null,
    category     text not null,
    priority     bigint not null,
    -- The namespace of a `scoped` parser.
    scope        text,
    tokens       text[] not null
);
create index library_index_syntax_module on library_index_syntax (image_sha256, module);
create index library_index_syntax_name on library_index_syntax (image_sha256, name);
