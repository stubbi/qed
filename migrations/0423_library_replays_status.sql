-- `GET /api/v1/status` shows each library image's replay (ADR 0048): the newest kernels it was
-- replayed under, with counts by state, and three keys before it
-- (`qed_core::read::library_replay`). Every new kernel profile adds a row per root, and no row is
-- ever removed. Without this index that read scans the whole table: 5,419 blocks and 32 ms at
-- 27,040 rows (two images, 52 keys of 260 roots each). With it, a backward probe per key finds
-- the key and its newest start, and only the newest four keys of each image are counted, from
-- the index alone: 403 blocks and 1.8 ms. Additive: one new index. A plain build in the
-- migration's transaction, as in 0419: it holds SHARE on `library_replays`, so the worker's writes
-- wait for it (241 ms at 27,040 rows, far less at the few keys there are today) while reads go on.
create index library_replays_status
    on library_replays (image_sha256, kernels_sha256, started_at) include (state, updated_at);
