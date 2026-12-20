-- Intake of checks of submitted exports (docs/decisions/0056-check-submitted-declarations.md,
-- Work 7; docs/verification.md, "Checks of submitted exports"). Additive: three new tables and two
-- indexes. The check itself, its account's cap, its queue and its deadline are `export_checks`
-- (0453, Work 6).
-- Nothing writes a row here while `QED_EXPORT_CHECKS` names no environment, which is the default.

set local lock_timeout = '2s';

-- The exports an account uploaded (`PUT /api/v1/exports/{sha256}`), as the intake scan found them.
-- The bytes are in the blob store under `sha256/<hex>`; this row says the account sent them, so
-- that its checks may name them, and that sending them again reads nothing.
create table check_exports (
    owner_id        uuid not null references identities(id),
    sha256          text not null check (sha256 ~ '^[0-9a-f]{64}$'),
    bytes           bigint not null check (bytes between 1 and 16777216),
    lines           bigint not null check (lines >= 1),
    declarations    integer not null check (declarations between 0 and 20000),
    module          text not null check (length(module) between 1 and 4096),
    imports         text[] not null check (cardinality(imports) <= 256),
    format_version  text not null,
    lean_githash    text not null,
    depth           integer not null check (depth >= 0),
    uploaded_at     timestamptz not null default now(),
    primary key (owner_id, sha256)
);
-- An account's uploads of the last day, summed against its daily byte budget, and the unused
-- uploads the retention sweep removes.
create index check_exports_owner_uploaded on check_exports (owner_id, uploaded_at);

-- The checks of a verification batch (items of `kind: "export"`). The batch's transaction records
-- each as pending with its item; the site then makes its check (`db::export_checks::create`) and
-- records the check, or the refusal that made none. A pending item is made when the same batch
-- request is sent again. A site process claims an item (`claimed_at`) before it makes its check, so
-- two sends of one request make one check per item; a claim older than two minutes is a lost
-- process's, and the next send takes it over.
create table verification_batch_checks (
    batch_id        uuid not null references verification_batches(id),
    ordinal         integer not null check (ordinal between 0 and 99),
    client_key      text not null check (length(client_key) between 1 and 128),
    environment_id  text not null,
    -- The item's check as the client sent it (`qed_source::check::CheckSpec`).
    request         jsonb not null check (jsonb_typeof(request) = 'object'),
    check_id        uuid references export_checks(id),
    code            text,
    message         text,
    next_step       text,
    created_at      timestamptz not null default now(),
    claimed_at      timestamptz,
    settled_at      timestamptz,
    primary key (batch_id, ordinal),
    unique (batch_id, client_key),
    check (check_id is null or code is null),
    check ((settled_at is null) = (check_id is null and code is null)),
    check ((code is null) = (message is null))
);
create index verification_batch_checks_pending on verification_batch_checks (batch_id)
    where settled_at is null;
create unique index verification_batch_checks_check on verification_batch_checks (check_id)
    where check_id is not null;

-- `POST /api/v1/checks` with an `Idempotency-Key`: the check the key made, so that sending the same
-- request again answers that check and makes none. A row whose check is null is a request in
-- progress, or one a lost process left, which the next request with the key takes over after a
-- minute. The retention sweep removes rows older than seven days.
create table check_requests (
    owner_id        uuid not null references identities(id),
    key             text not null check (length(key) between 1 and 128),
    request_sha256  text not null check (request_sha256 ~ '^[0-9a-f]{64}$'),
    check_id        uuid references export_checks(id),
    created_at      timestamptz not null default now(),
    primary key (owner_id, key)
);

-- An account's checks, newest first: `GET /api/v1/checks` and the count of a client's batch checks
-- in flight read this, not the whole table.
create index export_checks_owner_created on export_checks (owner_id, created_at desc, id desc);

grant insert, delete on check_exports to qed_web_access;
grant insert, update on verification_batch_checks to qed_web_access;
grant insert, update, delete on check_requests to qed_web_access;
