-- A refusal is a fault that QED's own policy decided from a run's inputs alone: a checkout or a
-- fetched package that holds what the input policy refuses, or a registry capture whose import
-- views the capture policy refuses (`qed_core::refusal`, docs/verification.md, "Refusals"). The
-- same inputs are refused again under the same policy and verifier.
--
-- `input_refusals` holds the latest refusal of a candidate's inputs under a policy: the policy the
-- refusing step named, the verifier the worker ran (`qed_worker::refusal::verifier`) and the run's
-- verification. A refusal under a new verifier replaces the row, so the table keeps one row per
-- inputs and policy. The fault sweep skips a candidate whose current inputs have a row under the
-- policy and the verifier it runs. The primary key serves that lookup.
create table input_refusals (
    candidate_id uuid not null references candidates(id),
    input_generation bigint not null check (input_generation >= 0),
    policy text not null check (policy <> ''),
    verifier text not null check (verifier ~ '^[0-9a-f]{64}$'),
    verification_id uuid not null references verifications(id),
    recorded_at timestamptz not null default now(),
    primary key (candidate_id, input_generation, policy)
);

-- A capture the capture policy refused ends its ledger row in `refused`, for good: the row's build
-- profile names the verify image, which holds the policy, so the same row would be refused again.
-- A release that changes the policy is a new profile, whose rows are its own.
alter table registry_package_capture_retries
    drop constraint registry_package_capture_retries_state_check,
    add constraint registry_package_capture_retries_state_check check (state in (
        'materializing','retry_due','recapture_queued','captured','exhausted','ineligible',
        'refused')),
    drop constraint registry_package_capture_retries_last_outcome_check,
    add constraint registry_package_capture_retries_last_outcome_check check (last_outcome in (
        'uploading','capture_fault','storage_fault','interrupted','recapture_failed',
        'recapture_queued','captured','ineligible','exhausted','refused'));
