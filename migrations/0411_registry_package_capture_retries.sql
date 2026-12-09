-- An ordinary proof verdict cannot be changed by package storage or publication.
-- Retain a bounded recovery marker alongside the original proof record. Each
-- retry appends a new ordinary verification only for the same reviewed input.
create table registry_package_capture_retries (
    id uuid primary key default gen_random_uuid(),
    candidate_id uuid not null references candidates(id),
    input_generation bigint not null check (input_generation >= 0),
    environment_id text not null references environments(id),
    policy_sha256 text not null check (policy_sha256 ~ '^[0-9a-f]{64}$'),
    review_sha256 text not null check (review_sha256 ~ '^[0-9a-f]{64}$'),
    store_id text not null check (store_id ~ '^[0-9a-f]{64}$'),
    profile_sha256 text not null check (profile_sha256 ~ '^[0-9a-f]{64}$'),
    project_key text not null,
    commit text not null check (commit ~ '^[0-9a-f]{40}$'),
    licence text not null check (licence in ('MIT','Apache-2.0','BSD-2-Clause','BSD-3-Clause')),
    verification_id uuid not null references verifications(id),
    retry_job_id uuid references jobs(id),
    retries integer not null default 0 check (retries between 0 and 2),
    state text not null check (state in ('materializing','retry_due','recapture_queued','captured','exhausted','ineligible')),
    last_outcome text not null check (last_outcome in ('uploading','capture_fault','storage_fault','interrupted','recapture_failed','recapture_queued','captured','ineligible','exhausted')),
    due_at timestamptz not null,
    updated_at timestamptz not null default clock_timestamp(),
    unique(candidate_id,input_generation,environment_id,policy_sha256,review_sha256,store_id,profile_sha256),
    check ((state='recapture_queued') = (retry_job_id is not null))
);
create index registry_package_capture_retries_due on registry_package_capture_retries
    (policy_sha256,store_id,profile_sha256,due_at,id)
    where state in ('materializing','retry_due','recapture_queued');
-- Candidate activity checks are queue-only, not history scans.
create index jobs_registry_recapture_active_candidate on jobs ((payload->>'candidate'))
    where kind='verify' and state in ('queued','running');

create view registry_package_current_capture_retries as
select q.*,c.cost_class,a.signing_key_sha256
from registry_package_capture_retries q
join registry_package_public_runs r on r.verification_id=q.verification_id
    and r.project_key=q.project_key and r.commit=q.commit
join verifications v on v.id=q.verification_id and v.candidate_id=q.candidate_id
    and v.candidate_input_generation=q.input_generation and v.environment_id=q.environment_id
join candidates c on c.id=q.candidate_id and c.input_generation=q.input_generation
    and c.kind='build' and c.visibility='public' and c.owner_id is null
    and c.state not in ('skipped','parked')
join projects p on p.id=c.project_id and p.visibility='public' and p.owner_id is null and p.licence=q.licence
join registry_package_active_policy a on a.singleton and a.enabled and a.source_policy_sha256=q.policy_sha256
    and a.store_id=q.store_id and q.review_sha256=any(a.source_review_sha256);

revoke all on registry_package_capture_retries,registry_package_current_capture_retries from qed_web_access,qed_signer_access;
revoke delete on registry_package_capture_retries from qed_worker_access;
revoke insert,update,delete on registry_package_current_capture_retries from qed_worker_access;
