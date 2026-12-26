-- The module graph of a library index (ADR 0057, decision 2): every module of the image with its
-- direct imports, as its `.olean` records them, and what the indexer found in it
-- (docs/library-index.md).
create table library_index_modules (
    image_sha256 text not null references library_indexes (image_sha256) on delete cascade,
    module       text not null,
    basis        text not null check (basis in ('given', 'replayed')),
    part         integer not null,
    imports      text[] not null,
    -- Every constant the module declares, and how many of them have a row.
    constants    integer not null,
    declarations integer not null,
    syntax       integer not null,
    -- What was left out: names with a part that starts with `_`, names Lean generates, and
    -- constants that rest on `sorryAx`.
    left_internal  integer not null,
    left_auxiliary integer not null,
    left_sorry     integer not null,
    -- Rows the indexer could not print or key whole.
    truncated    integer not null,
    errors       integer not null,
    -- The tokens the module adds to Lean's parser.
    tokens       text[] not null,
    primary key (image_sha256, module)
);
