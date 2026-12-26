-- How many library proofs of an image cite each name (ADR 0057, decision 2, the use count): each
-- citing declaration counts once. A part adds its counts in the transaction that marks it loaded,
-- so each part counts once.
create table library_index_uses (
    image_sha256 text not null references library_indexes (image_sha256) on delete cascade,
    name         text not null,
    uses         integer not null check (uses > 0),
    primary key (image_sha256, name)
);
