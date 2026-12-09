-- An exact captured package may wait for the next signed head. Pending objects are never
-- part of the public delivery index. The coordinator can inspect them only for exact signed
-- admission; insertion or readiness confers no verdict or delivery entitlement.
create table registry_package_pending (
    scope_id uuid not null check (scope_id = '00000000-0000-0000-0000-000000000000'),
    verification_id uuid not null unique references verifications(id),
    run_id uuid not null unique references runs(id),
    attestation_sha256 text not null unique check (attestation_sha256 ~ '^[0-9a-f]{64}$'),
    log_entry_seq bigint not null references log_entries(seq) check (log_entry_seq > 0),
    log_entry_sha256 text not null check (log_entry_sha256 ~ '^[0-9a-f]{64}$'),
    store_id text not null check (store_id ~ '^[0-9a-f]{64}$'),
    build_key text not null check (build_key ~ '^[0-9a-f]{64}$'),
    manifest_sha256 text not null,
    manifest_bytes bigint not null check (manifest_bytes > 0),
    transport_sha256 text not null,
    transport_bytes bigint not null check (transport_bytes > 0),
    source_tree_sha256 text not null,
    source_tree_bytes bigint not null check (source_tree_bytes > 0),
    toolchain_manifest_sha256 text not null,
    toolchain_manifest_bytes bigint not null check (toolchain_manifest_bytes > 0),
    build_profile_sha256 text not null,
    build_profile_bytes bigint not null check (build_profile_bytes > 0),
    mapping_sha256 text not null,
    mapping_bytes bigint not null check (mapping_bytes > 0),
    coverage_sha256 text not null,
    coverage_bytes bigint not null check (coverage_bytes between 1 and 8388608),
    root_olean_sha256 text not null,
    root_olean_bytes bigint not null check (root_olean_bytes between 1 and 33554432),
    repository text not null check (octet_length(repository) between 1 and 4096),
    subdirectory text not null check (octet_length(subdirectory) <= 255),
    project_key text not null check (octet_length(project_key) between 1 and 4096),
    commit text not null check (commit ~ '^[0-9a-f]{40}$'),
    toolchain text not null check (octet_length(toolchain) between 1 and 512),
    source_lock_sha256 text not null check (source_lock_sha256 ~ '^[0-9a-f]{64}$'),
    closure_sha256 text not null check (closure_sha256 ~ '^[0-9a-f]{64}$'),
    spdx_id text not null check (spdx_id in ('MIT','Apache-2.0','BSD-2-Clause','BSD-3-Clause')),
    source_policy_sha256 text not null check (source_policy_sha256 ~ '^[0-9a-f]{64}$'),
    source_review_sha256 text not null check (source_review_sha256 ~ '^[0-9a-f]{64}$'),
    file_count integer not null check (file_count between 1 and 8192),
    module_count integer not null check (module_count between 1 and 16),
    recorded_at timestamptz not null default clock_timestamp(),
    primary key (scope_id, verification_id, attestation_sha256),
    foreign key (scope_id, manifest_sha256, manifest_bytes) references registry_artifact_selections(scope_id,sha256,bytes),
    foreign key (scope_id, transport_sha256, transport_bytes) references registry_artifact_selections(scope_id,sha256,bytes),
    foreign key (scope_id, source_tree_sha256, source_tree_bytes) references registry_artifact_selections(scope_id,sha256,bytes),
    foreign key (scope_id, toolchain_manifest_sha256, toolchain_manifest_bytes) references registry_artifact_selections(scope_id,sha256,bytes),
    foreign key (scope_id, build_profile_sha256, build_profile_bytes) references registry_artifact_selections(scope_id,sha256,bytes),
    foreign key (scope_id, mapping_sha256, mapping_bytes) references registry_artifact_selections(scope_id,sha256,bytes),
    foreign key (scope_id, coverage_sha256, coverage_bytes) references registry_artifact_selections(scope_id,sha256,bytes),
    foreign key (scope_id, root_olean_sha256, root_olean_bytes) references registry_artifact_selections(scope_id,sha256,bytes)
);
create index registry_package_pending_ready on registry_package_pending(source_policy_sha256,store_id,log_entry_seq,verification_id);

-- All logical object identities, including the complete package files and raw coverage
-- views, are retained without copying bulk artifact bytes into Postgres. Slot and qualifier
-- are logical identity fields, never storage paths. Archive keys are scoped to this capture.
create table registry_package_pending_objects (
    scope_id uuid not null,
    verification_id uuid not null,
    attestation_sha256 text not null,
    kind text not null check (kind in ('manifest','transport','source_tree','toolchain_manifest','build_profile','mapping','coverage','synthetic_root','file','module_view','archive','coverage_view')),
    slot text not null check (octet_length(slot)<=4096),
    qualifier text not null check (octet_length(qualifier)<=512),
    sha256 text not null,
    bytes bigint not null,
    primary key(scope_id,verification_id,attestation_sha256,kind,slot,qualifier),
    foreign key(scope_id,verification_id,attestation_sha256) references registry_package_pending(scope_id,verification_id,attestation_sha256) deferrable initially deferred,
    foreign key(scope_id,sha256,bytes) references registry_artifact_selections(scope_id,sha256,bytes),
    check(
        (kind in ('manifest','transport','source_tree','toolchain_manifest','build_profile','mapping','coverage','synthetic_root') and slot='' and qualifier='')
        or (kind in ('file','module_view') and slot<>'' and qualifier='')
        or (kind='archive' and slot ~ '^[0-9a-f]{16}$' and qualifier ~ '^[0-9a-f]{16}$')
        or (kind='coverage_view' and slot in ('lean','lean4_lean') and qualifier<>'')
    )
);

-- Exact current public identity is checked at record and again during readiness/fetch.
create view registry_package_current_pending as
select p.* from registry_package_pending p
join registry_package_public_runs r on r.verification_id=p.verification_id and r.run_id=p.run_id
    and r.attestation_sha256=p.attestation_sha256 and r.project_key=p.project_key and r.commit=p.commit
    and r.toolchain=p.toolchain and r.source_lock_sha256=p.source_lock_sha256
join log_entries l on l.seq=p.log_entry_seq and l.verification_id=p.verification_id
    and l.attestation_sha256=p.attestation_sha256 and l.entry_sha256=p.log_entry_sha256;

create function registry_package_guard_pending_object() returns trigger language plpgsql as $$
begin
    perform pg_advisory_xact_lock(hashtextextended('registry-pending:' || new.verification_id::text,0));
    if exists(select 1 from registry_package_pending p where p.verification_id=new.verification_id) then
        raise exception 'registry package pending capture is sealed' using errcode='23514';
    end if;
    return new;
end; $$;
create trigger registry_package_pending_object_sealed before insert on registry_package_pending_objects
    for each row execute function registry_package_guard_pending_object();

create function registry_package_guard_pending() returns trigger language plpgsql as $$
begin
    perform pg_advisory_xact_lock(hashtextextended('registry-pending:' || new.verification_id::text,0));
    if not exists(select 1 from registry_package_public_runs r
        join log_entries l on l.verification_id=r.verification_id and l.attestation_sha256=r.attestation_sha256
        where r.verification_id=new.verification_id and r.run_id=new.run_id and r.attestation_sha256=new.attestation_sha256
          and r.project_key=new.project_key and r.commit=new.commit and r.toolchain=new.toolchain
          and r.source_lock_sha256=new.source_lock_sha256 and l.seq=new.log_entry_seq and l.entry_sha256=new.log_entry_sha256) then
        raise exception 'registry package pending public run differs' using errcode='23514';
    end if;
    if exists(select 1 from (values
        ('manifest',new.manifest_sha256,new.manifest_bytes),('transport',new.transport_sha256,new.transport_bytes),
        ('source_tree',new.source_tree_sha256,new.source_tree_bytes),('toolchain_manifest',new.toolchain_manifest_sha256,new.toolchain_manifest_bytes),
        ('build_profile',new.build_profile_sha256,new.build_profile_bytes),('mapping',new.mapping_sha256,new.mapping_bytes),
        ('coverage',new.coverage_sha256,new.coverage_bytes),('synthetic_root',new.root_olean_sha256,new.root_olean_bytes)) as required(kind,sha256,bytes)
        where not exists(select 1 from registry_package_pending_objects o where o.scope_id=new.scope_id
            and o.verification_id=new.verification_id and o.attestation_sha256=new.attestation_sha256
            and o.kind=required.kind and o.slot='' and o.qualifier='' and o.sha256=required.sha256 and o.bytes=required.bytes))
        or new.file_count<>(select count(*) from registry_package_pending_objects o where o.verification_id=new.verification_id and o.attestation_sha256=new.attestation_sha256 and o.kind='file')
        or new.module_count<>(select count(*) from registry_package_pending_objects o where o.verification_id=new.verification_id and o.attestation_sha256=new.attestation_sha256 and o.kind='module_view')
        or new.module_count<>(select count(*) from registry_package_pending_objects o where o.verification_id=new.verification_id and o.attestation_sha256=new.attestation_sha256 and o.kind='archive')
        or 2*(new.module_count+1)<>(select count(*) from registry_package_pending_objects o where o.verification_id=new.verification_id and o.attestation_sha256=new.attestation_sha256 and o.kind='coverage_view')
        or exists(select 1 from registry_package_pending_objects o join registry_artifact_selections s on s.scope_id=o.scope_id and s.sha256=o.sha256 and s.bytes=o.bytes where o.verification_id=new.verification_id and o.attestation_sha256=new.attestation_sha256 and s.store_id<>new.store_id) then
        raise exception 'registry package pending object index differs' using errcode='23514';
    end if;
    return new;
end; $$;
create trigger registry_package_pending_current before insert on registry_package_pending
    for each row execute function registry_package_guard_pending();

revoke all on registry_package_pending,registry_package_pending_objects,registry_package_current_pending from qed_web_access,qed_signer_access;
revoke update,delete on registry_package_pending,registry_package_pending_objects from qed_worker_access;
revoke insert,update,delete on registry_package_current_pending from qed_worker_access;
