-- Optional work inherits one already admitted single run's place at the verdict commit.
-- The verification is immutable. No reader of a verdict needs this table.
set local lock_timeout = '5s';
create table pair_diagnostics (
    verification_id uuid primary key references verifications(id) on delete cascade,
    id uuid not null unique default gen_random_uuid(),
    cost_class text not null,
    active_until timestamptz,
    report_sha256 text check (report_sha256 ~ '^[0-9a-f]{64}$'),
    check (active_until is null or report_sha256 is null)
);
create index pair_diagnostics_active on pair_diagnostics(active_until) where active_until is not null;
