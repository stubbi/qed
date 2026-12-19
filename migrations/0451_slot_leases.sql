-- Leases of slots, the ready sandboxes of ADR 0055 (docs/verification.md, "Slots"). A lease gives
-- one slot pod to one step of one claim of a job (ADR 0018, decision 3; ADR 0025, decision 4). Its
-- generation is unique and only grows; the slot binds every frame of its answer to the lease and
-- its generation. A pod serves one lease: its name is unique here, so a second lease of the same
-- pod cannot be made. A run whose steps a slot served is recorded only in the transaction that
-- holds the job (`jobs::lock_running`), and only when every lease it names is this claim's and
-- ended; that transaction marks them recorded.
create table slot_leases (
    id          uuid primary key,
    generation  bigint generated always as identity unique,
    pod         text not null unique,
    pool        text not null,
    job_id      uuid not null references jobs(id) on delete cascade,
    -- `jobs.locked_at` of the claim the lease was made under.
    claim       timestamptz,
    worker      text not null,
    run_id      uuid not null,
    step        text not null,
    -- leased: the slot has the request or will; ended: its answer was read and its exit watched;
    -- recorded: the run's record names it; void: it serves nothing, and its pod is deleted.
    state       text not null default 'leased'
                check (state in ('leased', 'ended', 'recorded', 'void')),
    leased_at   timestamptz not null default now(),
    ended_at    timestamptz
);
create index slot_leases_job on slot_leases (job_id);
create index slot_leases_leased_at on slot_leases (leased_at);
