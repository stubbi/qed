-- Model reviews of statements (ADR 0001, docs/reviews.md). Additive: four new tables.
-- Written only by qed-review. A review is an opinion, never a verdict: these tables have no
-- foreign key to, no trigger on and no write into any table that holds a verdict, and no
-- verified count reads them. Foreign keys run only between the review tables themselves.

create table review_requests (
    id                  uuid primary key,
    theorem_id          uuid not null,                -- theorems.id
    statement_sha256    text not null,
    provider            text not null check (provider ~ '^[a-z0-9-]+$'),
    model               text not null,
    prompt_version      text not null,
    state               text not null default 'queued'
                        check (state in ('queued', 'waiting_budget', 'running', 'done', 'failed')),
    reason              text,                         -- 'code: message' of why it waits or failed
    attempts            int not null default 0 check (attempts >= 0),
    next_attempt_at     timestamptz not null,
    lease_expires_at    timestamptz,
    reserved_micro_usd  bigint not null default 0 check (reserved_micro_usd >= 0),
    reserved_month      date,
    review_id           uuid,
    created_at          timestamptz not null,
    updated_at          timestamptz not null,
    unique (theorem_id, statement_sha256, provider, model, prompt_version)
);
create index review_requests_due on review_requests (next_attempt_at, created_at)
    where state in ('queued', 'waiting_budget');
create index review_requests_running on review_requests (lease_expires_at) where state = 'running';

-- Every answered call, valid or not. Readers see only outcome 'valid'.
create table reviews (
    id                uuid primary key,
    request_id        uuid not null references review_requests(id),
    theorem_id        uuid not null,
    statement_sha256  text not null,
    provider          text not null,
    model             text not null,
    model_version     text not null,                  -- as the provider's response names it
    prompt_version    text not null,
    prompt_sha256     text not null,
    inputs_sha256     text not null,                  -- canonical JSON of the inputs
    outcome           text not null check (outcome in ('valid', 'off_schema', 'refused', 'truncated')),
    faithful          text check (faithful in ('yes', 'no', 'unclear')),
    output            jsonb,
    raw_output        text not null,
    error             text,
    input_tokens      bigint not null check (input_tokens >= 0),
    output_tokens     bigint not null check (output_tokens >= 0),
    cost_micro_usd    bigint not null check (cost_micro_usd >= 0),
    response_id       text,
    started_at        timestamptz not null,
    completed_at      timestamptz not null,
    check ((outcome = 'valid') = (faithful is not null and output is not null))
);
create index reviews_subject on reviews (theorem_id, statement_sha256, prompt_version, completed_at);

create table review_agreements (
    id                uuid primary key,
    theorem_id        uuid not null,
    statement_sha256  text not null,
    prompt_version    text not null,
    review_a          uuid not null references reviews(id),
    review_b          uuid not null references reviews(id),
    provider_a        text not null,
    provider_b        text not null,
    faithful_a        text not null check (faithful_a in ('yes', 'no', 'unclear')),
    faithful_b        text not null check (faithful_b in ('yes', 'no', 'unclear')),
    agree             boolean not null,
    computed_at       timestamptz not null,
    unique (review_a, review_b),
    check (provider_a < provider_b),
    check (agree = (faithful_a = faithful_b))
);
create index review_agreements_subject on review_agreements (theorem_id, statement_sha256, computed_at);

-- The monthly budget in micro-dollars (1 USD = 1,000,000). A review holds its worst-case cost
-- here before it calls a provider and settles to the billed tokens afterwards.
create table review_budget_months (
    month               date primary key check (extract(day from month) = 1),
    budget_micro_usd    bigint not null check (budget_micro_usd >= 0),
    reserved_micro_usd  bigint not null default 0 check (reserved_micro_usd >= 0),
    spent_micro_usd     bigint not null default 0 check (spent_micro_usd >= 0),
    updated_at          timestamptz not null
);
