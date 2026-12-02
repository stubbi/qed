-- New results first: lists, feeds and the API order and filter listed theorems by the date QED
-- first verified them (theorems.first_verified_at, written by the worker). Additive only.
create index if not exists web_theorems_listed_new
    on theorems (first_verified_at desc nulls last, id desc)
    where status in ('verified', 'conditional');
create index if not exists web_theorems_project_new
    on theorems (project_id, first_verified_at desc nulls last, id desc)
    where status in ('verified', 'conditional');
