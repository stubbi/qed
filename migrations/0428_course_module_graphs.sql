-- What the course on /learn follows in a course draft's file (docs/decisions/0014-course-on-learn.md).
-- Additive: one new column and one new table. Described for the site in docs/schema-changes.md.
--
-- `declarations.closure_sha256`: the Merkle hash of a constant and everything it refers to,
-- transitively (qed-verify `Export::closure_hash`). Recorded for course drafts only; null for
-- every other run and for older rows.
alter table declarations add column closure_sha256 text check (closure_sha256 ~ '^[0-9a-f]{64}$');

-- One row per verification of a course draft: each constant its own module adds, auxiliary and
-- unlisted ones included, with the constants its type and value refer to directly
-- (`{"refs": {name: [name, ...]}, "cut": bool}`, qed-verify `analysis::module_graph`). Its size
-- is linear in the file's; past the verifier's budget it is empty and `cut`. Evidence: the
-- worker appends a row with its verification and never changes one.
create table module_graphs (
    verification_id uuid primary key references verifications(id),
    graph           jsonb not null
);
revoke update, delete on module_graphs from qed_worker_access;
