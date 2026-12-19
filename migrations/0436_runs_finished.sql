-- `GET /api/v1/status` counts the runs of every visibility that ended in the last hour and day, by
-- result (only public runs by verdict), and reads when the last one ended
-- (`qed_core::read::registry::RUNS_SQL`). Without an index on `finished_at` each call reads all of
-- `runs`, which gains a row for every run and keeps them all. With it, the counts read the last
-- day's rows, from the index alone where their pages are all visible, and the last end is one
-- backward probe. Additive: one new index. A plain build in the migration's transaction, as in
-- 0419: it holds SHARE on `runs`, so the worker's writes wait for it while reads go on.
create index runs_finished on runs (finished_at) include (state, result, visibility)
    where finished_at is not null;
