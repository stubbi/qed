-- A refusal is a fault that QED's own policy decided from a run's inputs alone: a checkout or a
-- fetched package that holds what the input policy refuses, or a registry capture whose import
-- views the capture policy refuses (`qed_core::refusal`, docs/verification.md, "Refusals"). The
-- same inputs are refused again under the same policy and verifier, so they are not run again
-- until one of the two changes, and then once more.
--
-- `input_refusals` holds a run's refusal: the candidate's inputs, the policy the refusing step
-- named, the verifier the worker ran (`qed_worker::refusal::verifier`) and the run's verification.
-- The fault sweep skips a candidate whose current inputs have a row under the policy and verifier
-- it runs. The primary key serves that lookup.
create table input_refusals (
    candidate_id uuid not null references candidates(id),
    input_generation bigint not null check (input_generation >= 0),
    policy text not null check (policy <> ''),
    verifier text not null check (verifier ~ '^[0-9a-f]{64}$'),
    verification_id uuid not null references verifications(id),
    recorded_at timestamptz not null default now(),
    primary key (candidate_id, input_generation, policy, verifier)
);

-- A capture the capture policy refused ends its ledger row in `refused`, with the verifier it was
-- refused under. The ledger schedules no recapture of it under that verifier, and one under
-- another. The ledger holds a row per reviewed source, so the checks validate few rows.
alter table registry_package_capture_retries
    add column refused_under text check (refused_under ~ '^[0-9a-f]{64}$');
alter table registry_package_capture_retries
    drop constraint registry_package_capture_retries_state_check,
    add constraint registry_package_capture_retries_state_check check (state in (
        'materializing','retry_due','recapture_queued','captured','exhausted','ineligible',
        'refused')),
    drop constraint registry_package_capture_retries_last_outcome_check,
    add constraint registry_package_capture_retries_last_outcome_check check (last_outcome in (
        'uploading','capture_fault','storage_fault','interrupted','recapture_failed',
        'recapture_queued','captured','ineligible','exhausted','refused')),
    add constraint registry_package_capture_retries_refused_check
        check (state <> 'refused' or refused_under is not null);
