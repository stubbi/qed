-- Which Lean toolchains people ask for (ADR 0052, decision 2). A request for a toolchain no
-- environment serves is refused; this row keeps the ask, so the toolchains page can show it and
-- the operator can see what to qualify next. One row per toolchain, account and entry point:
-- asking again moves `at`, it does not add a vote. An anonymous ask (no account) counts once per
-- entry point. The site writes it from the paths that refuse a toolchain; nothing reads it back
-- into a verdict.
create table toolchain_demand (
    toolchain  text        not null check (toolchain <> '' and length(toolchain) <= 200),
    account_id uuid        references identities (id) on delete cascade,
    via        text        not null check (via in ('native', 'batch', 'learn')),
    at         timestamptz not null default now(),
    unique nulls not distinct (toolchain, account_id, via)
);
create index toolchain_demand_toolchain_at on toolchain_demand (toolchain, at);

grant insert, update on table toolchain_demand to qed_web_access;
