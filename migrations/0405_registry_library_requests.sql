-- Durable prospective package builds. A pending request does not occupy a worker slot,
-- create a Job or grant package admission. A later reviewed scheduler must atomically
-- link the ordinary library job and free the pending slot.
create table registry_library_requests (
    request_id   uuid primary key default gen_random_uuid()
        check (request_id <> '00000000-0000-0000-0000-000000000000'),
    scope_id     uuid not null references registry_artifact_scopes(id),
    build_key    text not null check (build_key ~ '^[0-9a-f]{64}$'),
    build_inputs bytea not null check (octet_length(build_inputs) between 1 and 1048576),
    pending_slot smallint unique check (pending_slot between 1 and 256),
    job_id       uuid unique references jobs(id),
    requested_at timestamptz not null default clock_timestamp(),
    unique (scope_id, build_key),
    check (encode(sha256(build_inputs), 'hex') = build_key),
    check ((job_id is null) = (pending_slot is not null))
);

-- The current adapter may append pending input records only. No runtime role can
-- assign a job, edit a request or delete it. The site and signer cannot read it.
revoke all on registry_library_requests from qed_web_access, qed_worker_access, qed_signer_access;
grant select on registry_library_requests to qed_worker_access;
grant insert (scope_id, build_key, build_inputs, pending_slot) on registry_library_requests to qed_worker_access;
