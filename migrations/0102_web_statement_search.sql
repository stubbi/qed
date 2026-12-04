-- "Has this been proved already?": the closest statements by trigram similarity.
create index if not exists web_declarations_type_trgm on declarations using gin (type_text gin_trgm_ops);
