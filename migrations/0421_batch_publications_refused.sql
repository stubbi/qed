-- Every `publish` job reads its source's items refused for what GitHub showed (`begin_check`), and
-- a refusal of a source for its own files reaches them. Without this index both read the whole
-- table: 77.8 ms at 1,000,000 rows over 10,000 sources, 0.044 ms with it.
create index batch_publications_refused on batch_publications (source_id)
    where state = 'source_refused';
