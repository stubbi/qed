-- Held run placement ledger. No operation may open or release the scope using the worker role.
-- External create-authority closure and authoritative drain still need qualification (ADR 0040).
create table run_placement_scopes (
    id uuid primary key check (id <> '00000000-0000-0000-0000-000000000000'),
    namespace text not null check (namespace ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'),
    pool text not null check (pool ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'),
    epoch bigint not null check (epoch > 0),
    process_id uuid not null check (process_id <> '00000000-0000-0000-0000-000000000000'),
    opened boolean not null default false,
    unique (namespace, pool)
);

create function run_placement_writer_transition() returns trigger language plpgsql as $$
begin
    if tg_op = 'INSERT' then
        if new.epoch <> 1 or new.opened then
            raise exception 'placement scope starts closed at epoch one' using errcode = '23514';
        end if;
    elsif new.id <> old.id or new.namespace <> old.namespace or new.pool <> old.pool then
        raise exception 'placement scope identity is immutable' using errcode = '23514';
    elsif new.epoch <> old.epoch or new.process_id <> old.process_id then
        if new.epoch - 1 <> old.epoch or new.process_id = old.process_id then
            raise exception 'invalid placement writer advance' using errcode = '23514';
        end if;
        new.opened := false;
    elsif new.opened and not old.opened and exists(
        select 1 from run_placement_reservations where scope_id = old.id and released_at is null
    ) then
        raise exception 'placement has retained reservations' using errcode = '23514';
    end if;
    return new;
end;
$$;
create trigger run_placement_writer_transition
before insert or update on run_placement_scopes
for each row execute function run_placement_writer_transition();

-- A run ID and claim name remain tombstones. There is no release transition in this cut.
create table run_placement_reservations (
    run_id uuid primary key check (run_id <> '00000000-0000-0000-0000-000000000000'),
    scope_id uuid not null references run_placement_scopes(id),
    epoch bigint not null check (epoch > 0),
    claim_name text not null unique check (claim_name = 'qed-run-' || run_id::text),
    node text check (node is null or (length(node) between 1 and 253 and node ~ '^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$')),
    draining boolean not null default false,
    ambiguous boolean not null default false check (not ambiguous or draining),
    released_at timestamptz,
    unique (run_id, scope_id, epoch)
);
create unique index run_placement_one_unknown on run_placement_reservations(scope_id)
    where released_at is null and node is null;
create unique index run_placement_unique_node on run_placement_reservations(scope_id,node)
    where released_at is null and node is not null;
create function run_placement_reservation_transition() returns trigger language plpgsql as $$
begin
    if tg_op = 'INSERT' then
        if new.node is not null or new.draining or new.ambiguous or new.released_at is not null then
            raise exception 'placement reservation must start unresolved' using errcode = '23514';
        end if;
        -- A second guard for the adapter's scope lock. Raw inserts cannot allocate in a closed
        -- or stale scope or exceed its retained reservation budget.
        perform 1 from run_placement_scopes where id=new.scope_id and epoch=new.epoch and opened for update;
        if not found or (select count(*) from run_placement_reservations
            where scope_id=new.scope_id and released_at is null) >= 3
            or exists(select 1 from run_placement_reservations where scope_id=new.scope_id
                      and released_at is null and (node is null or ambiguous)) then
            raise exception 'placement initial allocation unavailable' using errcode = '23514';
        end if;
    elsif new.run_id <> old.run_id or new.scope_id <> old.scope_id or new.epoch <> old.epoch
       or new.claim_name <> old.claim_name or new.released_at is distinct from old.released_at
       or (old.node is not null and new.node is distinct from old.node)
       or (old.draining and not new.draining) or (old.ambiguous and not new.ambiguous) then
        raise exception 'invalid placement reservation transition' using errcode = '23514';
    end if;
    return new;
end;
$$;
create trigger run_placement_reservation_transition
before insert or update on run_placement_reservations
for each row execute function run_placement_reservation_transition();

-- Every grant is immutable and its Job name is globally never reused. A grant is not permission
-- to create: external dispatch is held. Bind the exact rendered spec separately after allocation.
create table run_placement_grants (
    id uuid primary key check (id <> '00000000-0000-0000-0000-000000000000'),
    run_id uuid not null,
    scope_id uuid not null,
    epoch bigint not null,
    job_name text not null unique check (job_name = 'qed-place-' || id::text),
    required_node text,
    excluded_nodes text[] not null,
    check ((required_node is null and cardinality(excluded_nodes) <= 2)
           or (required_node is not null and cardinality(excluded_nodes)=0)),
    foreign key (run_id, scope_id, epoch) references run_placement_reservations(run_id,scope_id,epoch),
    unique (scope_id,id)
);
create unique index run_placement_one_initial on run_placement_grants(run_id) where required_node is null;
create table run_placement_specs (
    grant_id uuid primary key references run_placement_grants(id),
    spec_sha256 text not null check (spec_sha256 ~ '^[0-9a-f]{64}$')
);
-- Within a scope, a UID belongs to one grant and one kind, including retired-in-run objects.
create table run_placement_objects (
    scope_id uuid not null,
    grant_id uuid not null,
    kind text not null check (kind in ('job','pod')),
    uid text not null check (octet_length(uid) between 1 and 128 and uid !~ '[[:space:][:cntrl:]]'),
    primary key (scope_id,uid),
    unique (scope_id,grant_id,kind),
    foreign key (scope_id,grant_id) references run_placement_grants(scope_id,id)
);

-- No web/signer exposure. The worker appends immutable grants/specs/objects and can only advance
-- the writer or conservatively record a reservation's node/drain. It cannot open, release or delete.
revoke select on run_placement_scopes, run_placement_reservations, run_placement_grants,
    run_placement_specs, run_placement_objects from qed_web_access;
revoke update, delete on run_placement_scopes, run_placement_reservations,
    run_placement_grants, run_placement_specs, run_placement_objects from qed_worker_access;
grant update (epoch,process_id) on run_placement_scopes to qed_worker_access;
grant update (node,draining,ambiguous) on run_placement_reservations to qed_worker_access;
