-- Held exact-version artifact records (ADR 0042). These tables grant no proof verdict, package
-- admission or delivery entitlement. The future library-run coordinator must bind its authority
-- to the dedicated artifact writer lease before using this ledger.

create table registry_artifact_scopes (
    id       uuid primary key,
    owner_id uuid references identities(id),
    check ((id = '00000000-0000-0000-0000-000000000000') = (owner_id is null)),
    check (owner_id is null or owner_id = id)
);
insert into registry_artifact_scopes (id) values ('00000000-0000-0000-0000-000000000000');

-- Scope and store stay fixed for a writer run; only an expired lease may advance its fence.
-- Run IDs here are issued by the trusted caller; actual library-run scheduling is still held.
create table registry_artifact_writers (
    run_id     uuid primary key check (run_id <> '00000000-0000-0000-0000-000000000000'),
    scope_id   uuid not null references registry_artifact_scopes(id),
    store_id   text not null check (store_id ~ '^[0-9a-f]{64}$'),
    fence      bigint not null check (fence > 0),
    expires_at timestamptz not null,
    unique (run_id, scope_id, store_id)
);

create function registry_artifact_advance_writer() returns trigger
language plpgsql as $$
begin
    if new.expires_at <= clock_timestamp()
       or new.expires_at > clock_timestamp() + interval '1 hour' then
        raise exception 'invalid artifact writer expiry' using errcode = '23514';
    end if;
    if tg_op = 'INSERT' then
        if new.fence <> 1 then
            raise exception 'invalid initial artifact writer fence' using errcode = '23514';
        end if;
    elsif new.run_id <> old.run_id or new.scope_id <> old.scope_id or new.store_id <> old.store_id
          or old.expires_at > clock_timestamp() or new.fence - 1 <> old.fence then
        raise exception 'invalid artifact writer fence advance' using errcode = '23514';
    end if;
    return new;
end;
$$;

create trigger registry_artifact_advance_writer
before insert or update on registry_artifact_writers
for each row execute function registry_artifact_advance_writer();

-- Every dispatch burns the generation, including writes with uncertain outcomes. Never delete
-- this row when reclaiming an unreferenced object.
create table registry_artifact_allocations (
    generation   uuid primary key check (generation <> '00000000-0000-0000-0000-000000000000'),
    scope_id     uuid not null,
    store_id     text not null,
    sha256       text not null check (sha256 ~ '^[0-9a-f]{64}$'),
    bytes        bigint not null check (bytes between 0 and 1073741824),
    object_key   text not null,
    writer_run   uuid not null,
    writer_fence bigint not null check (writer_fence > 0),
    dispatched_at timestamptz not null default clock_timestamp(),
    foreign key (writer_run, scope_id, store_id)
        references registry_artifact_writers (run_id, scope_id, store_id),
    unique (store_id, object_key),
    unique (generation, writer_fence),
    unique (generation, sha256, bytes, writer_fence),
    unique (generation, scope_id, store_id, sha256, bytes),
    check (object_key = (
        case when scope_id = '00000000-0000-0000-0000-000000000000' then ''
        else 'owners/' || scope_id::text || '/' end
        || 'allocations/' || generation::text || '/' || sha256
    ))
);
create index registry_artifact_allocations_writer on registry_artifact_allocations (writer_run);

create table registry_artifact_receipts (
    generation   uuid primary key,
    version_id   text not null check (
        octet_length(version_id) between 1 and 1024
        and version_id <> 'null'
        and version_id !~ '[[:space:][:cntrl:]]'
    ),
    writer_fence bigint not null,
    received_at  timestamptz not null default clock_timestamp(),
    foreign key (generation, writer_fence)
        references registry_artifact_allocations (generation, writer_fence),
    unique (generation, version_id)
);

create table registry_artifact_byte_checks (
    generation   uuid primary key,
    version_id   text not null,
    sha256       text not null,
    bytes        bigint not null,
    writer_fence bigint not null,
    checked_at   timestamptz not null default clock_timestamp(),
    foreign key (generation, version_id)
        references registry_artifact_receipts (generation, version_id),
    foreign key (generation, sha256, bytes, writer_fence)
        references registry_artifact_allocations (generation, sha256, bytes, writer_fence),
    unique (generation, version_id, sha256, bytes)
);

-- Scope and digest choose one immutable physical version. Length is bound by the evidence,
-- rather than making a second address for a conflicting length.
create table registry_artifact_selections (
    scope_id    uuid not null,
    sha256      text not null,
    bytes       bigint not null,
    store_id    text not null,
    generation  uuid not null,
    version_id  text not null,
    selected_at timestamptz not null default clock_timestamp(),
    primary key (scope_id, sha256),
    foreign key (generation, scope_id, store_id, sha256, bytes)
        references registry_artifact_allocations (generation, scope_id, store_id, sha256, bytes),
    foreign key (generation, version_id, sha256, bytes)
        references registry_artifact_byte_checks (generation, version_id, sha256, bytes)
);

-- No web reader until entitlement and delivery are qualified. The trusted worker may append
-- ledger evidence but may not replace or delete it, or delete writer leases.
revoke select on registry_artifact_scopes, registry_artifact_writers, registry_artifact_allocations,
    registry_artifact_receipts, registry_artifact_byte_checks, registry_artifact_selections
    from qed_web_access;
revoke update, delete on registry_artifact_scopes, registry_artifact_allocations,
    registry_artifact_receipts, registry_artifact_byte_checks, registry_artifact_selections
    from qed_worker_access;
revoke delete on registry_artifact_writers from qed_worker_access;
