-- A receipt accounts for bytes. Only fresh private FC qualification requests can use
-- the additional space. Intake, storage and worker each check the approved owner.
-- Existing rows satisfy the new upper bound. Avoid a table scan under an exclusive lock.
set local lock_timeout = '5s';
alter table check_sources
    drop constraint check_sources_bytes_check,
    add constraint check_sources_bytes_check check (bytes between 1 and 524288) not valid;
