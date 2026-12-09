-- Held immutable public package delivery index. A build key may name several exact output
-- manifests; a package may have several stock transport descriptors and independently signed
-- admissions. None is a latest/preferred pointer. No web role gets raw object access.
alter table registry_artifact_selections
    add unique (scope_id, sha256, bytes);

create table registry_package_versions (
    scope_id uuid not null check (scope_id = '00000000-0000-0000-0000-000000000000'),
    manifest_sha256 text not null,
    manifest_bytes bigint not null check (manifest_bytes > 0),
    build_key text not null check (build_key ~ '^[0-9a-f]{64}$'),
    source_tree_sha256 text not null,
    source_tree_bytes bigint not null check (source_tree_bytes > 0),
    toolchain_manifest_sha256 text not null,
    toolchain_manifest_bytes bigint not null check (toolchain_manifest_bytes > 0),
    build_profile_sha256 text not null,
    build_profile_bytes bigint not null check (build_profile_bytes > 0),
    project_key text not null check (octet_length(project_key) between 1 and 4096),
    commit text not null check (commit ~ '^[0-9a-f]{40}$'),
    toolchain text not null check (octet_length(toolchain) between 1 and 512),
    source_lock_sha256 text not null check (source_lock_sha256 ~ '^[0-9a-f]{64}$'),
    file_count integer not null check (file_count between 1 and 8192),
    view_count integer not null check (view_count between 1 and 16),
    primary key (scope_id, manifest_sha256),
    foreign key (scope_id, manifest_sha256, manifest_bytes)
        references registry_artifact_selections (scope_id, sha256, bytes),
    foreign key (scope_id, source_tree_sha256, source_tree_bytes)
        references registry_artifact_selections (scope_id, sha256, bytes),
    foreign key (scope_id, toolchain_manifest_sha256, toolchain_manifest_bytes)
        references registry_artifact_selections (scope_id, sha256, bytes),
    foreign key (scope_id, build_profile_sha256, build_profile_bytes)
        references registry_artifact_selections (scope_id, sha256, bytes)
);
create index registry_package_versions_build on registry_package_versions (scope_id, build_key, manifest_sha256);

create table registry_package_files (
    scope_id uuid not null,
    manifest_sha256 text not null,
    path text not null check (octet_length(path) between 1 and 4096),
    sha256 text not null,
    bytes bigint not null,
    primary key (scope_id, manifest_sha256, path),
    foreign key (scope_id, manifest_sha256) references registry_package_versions (scope_id, manifest_sha256),
    foreign key (scope_id, sha256, bytes) references registry_artifact_selections (scope_id, sha256, bytes)
);

create table registry_package_module_views (
    scope_id uuid not null,
    manifest_sha256 text not null,
    module text not null check (octet_length(module) between 1 and 512),
    sha256 text not null,
    bytes bigint not null check (bytes between 1 and 33554432),
    primary key (scope_id, manifest_sha256, module),
    foreign key (scope_id, manifest_sha256) references registry_package_versions (scope_id, manifest_sha256),
    foreign key (scope_id, sha256, bytes) references registry_artifact_selections (scope_id, sha256, bytes)
);

create table registry_package_transports (
    scope_id uuid not null,
    manifest_sha256 text not null,
    transport_sha256 text not null,
    transport_bytes bigint not null check (transport_bytes > 0),
    mapping_sha256 text not null,
    mapping_bytes bigint not null check (mapping_bytes > 0),
    archive_count integer not null check (archive_count between 1 and 16),
    primary key (scope_id, manifest_sha256, transport_sha256),
    foreign key (scope_id, manifest_sha256) references registry_package_versions (scope_id, manifest_sha256),
    foreign key (scope_id, transport_sha256, transport_bytes) references registry_artifact_selections (scope_id, sha256, bytes),
    foreign key (scope_id, mapping_sha256, mapping_bytes) references registry_artifact_selections (scope_id, sha256, bytes)
);

create table registry_package_archives (
    scope_id uuid not null,
    manifest_sha256 text not null,
    transport_sha256 text not null,
    input_hash text not null check (input_hash ~ '^[0-9a-f]{16}$'),
    lake_hash text not null check (lake_hash ~ '^[0-9a-f]{16}$'),
    sha256 text not null,
    bytes bigint not null check (bytes between 1 and 16777216),
    primary key (scope_id, manifest_sha256, transport_sha256, input_hash),
    unique (scope_id, manifest_sha256, transport_sha256, lake_hash),
    foreign key (scope_id, manifest_sha256, transport_sha256) references registry_package_transports (scope_id, manifest_sha256, transport_sha256),
    foreign key (scope_id, sha256, bytes) references registry_artifact_selections (scope_id, sha256, bytes)
);

create table registry_package_admissions (
    scope_id uuid not null,
    manifest_sha256 text not null,
    transport_sha256 text not null,
    verification_id uuid not null unique references verifications(id),
    run_id uuid not null unique references runs(id),
    attestation_sha256 text not null unique check (attestation_sha256 ~ '^[0-9a-f]{64}$'),
    log_entry_seq bigint not null references log_entries(seq) check (log_entry_seq > 0),
    log_entry_sha256 text not null check (log_entry_sha256 ~ '^[0-9a-f]{64}$'),
    signed_head_seq bigint not null references log_heads(seq) check (signed_head_seq >= log_entry_seq),
    signed_head_sha256 text not null check (signed_head_sha256 ~ '^[0-9a-f]{64}$'),
    signing_key_sha256 text not null check (signing_key_sha256 ~ '^[0-9a-f]{64}$'),
    head_key_id text not null check (head_key_id ~ '^ed25519:[0-9a-f]{16}$'),
    head_signature text not null check (octet_length(head_signature)=88),
    coverage_sha256 text not null,
    coverage_bytes bigint not null check (coverage_bytes between 1 and 8388608),
    root_olean_sha256 text not null,
    root_olean_bytes bigint not null check (root_olean_bytes between 1 and 33554432),
    closure_sha256 text not null check (closure_sha256 ~ '^[0-9a-f]{64}$'),
    spdx_id text not null check (spdx_id in ('MIT','Apache-2.0','BSD-2-Clause','BSD-3-Clause')),
    source_policy_sha256 text not null check (source_policy_sha256 ~ '^[0-9a-f]{64}$'),
    source_review_sha256 text not null check (source_review_sha256 ~ '^[0-9a-f]{64}$'),
    admitted_at timestamptz not null default clock_timestamp(),
    primary key (scope_id, manifest_sha256, transport_sha256, verification_id),
    foreign key (scope_id, manifest_sha256, transport_sha256) references registry_package_transports (scope_id, manifest_sha256, transport_sha256),
    foreign key (scope_id, coverage_sha256, coverage_bytes) references registry_artifact_selections (scope_id, sha256, bytes),
    foreign key (scope_id, root_olean_sha256, root_olean_bytes) references registry_artifact_selections (scope_id, sha256, bytes)
);

-- Exact bound raw view evidence named by the sealed coverage report. References to source
-- paths are not accepted; these logical labels are generated by the qualified observer.
create table registry_package_coverage_views (
    scope_id uuid not null,
    manifest_sha256 text not null,
    transport_sha256 text not null,
    verification_id uuid not null,
    observer text not null check (observer in ('lean','lean4_lean')),
    target text not null check (octet_length(target) between 1 and 512),
    sha256 text not null,
    bytes bigint not null check (bytes between 1 and 33554432),
    primary key (scope_id,manifest_sha256,transport_sha256,verification_id,observer,target),
    foreign key (scope_id,manifest_sha256,transport_sha256,verification_id)
        references registry_package_admissions(scope_id,manifest_sha256,transport_sha256,verification_id)
        deferrable initially deferred,
    foreign key (scope_id,sha256,bytes) references registry_artifact_selections(scope_id,sha256,bytes)
);

-- Recheck the same public intersection as the exact signed project reader. The row is
-- checked during admission and again at every authorized delivery lookup. It is not a
-- source entitlement or a replacement for cryptographic inclusion verification.
create view registry_package_public_runs as
select v.id as verification_id, r.id as run_id, v.attestation_sha256, p.repo_key as project_key,
       b.commit, b.toolchain, b.manifest_sha256 as source_lock_sha256
from verifications v
join runs r on r.id=v.run_id and r.verification_id=v.id and r.state='finished'
    and r.runner='qed' and r.result='pass' and r.visibility='public' and r.owner_id is null
    and r.candidate_id is not distinct from v.candidate_id and r.environment_id=v.environment_id
    and r.subject_sha256=v.subject_sha256 and r.kind=v.kind and r.finished_at is not null
join candidates c on c.id=v.candidate_id and c.kind='build' and c.visibility='public' and c.owner_id is null
join builds b on b.id=v.build_id and b.visibility='public' and b.project_id=c.project_id and b.environment_id=v.environment_id
join projects p on p.id=b.project_id and p.visibility='public' and p.owner_id is null
join environments e on e.id=v.environment_id
where v.kind='project' and v.runner='qed' and v.result='pass' and v.visibility='public' and v.owner_id is null
    and c.source_id not in ('native','verification-requests')
    and v.attestation->'subject'->>'kind'='project' and not (v.attestation ? 'research_dependency')
    and v.attestation->'run'->>'run_id'=r.id::text
    and v.attestation->'subject'->>'source'=c.source_id
    and v.attestation->'subject'->>'external_id'=c.external_id
    and v.attestation->'subject'->>'repo'=p.repo_url
    and v.attestation->'subject'->>'commit'=b.commit
    and v.attestation->'subject'->>'manifest_sha256'=b.manifest_sha256
    and v.attestation->'subject'->>'toolchain_file'=b.toolchain and b.toolchain=e.toolchain
    and v.attestation->'environment'->'packages'=e.packages
    and not exists (select 1 from verification_batch_items i where i.candidate_id=v.candidate_id)
    and not exists (select 1 from verification_batch_items i where i.job_id=r.job_id);

create view registry_package_current_admissions as
select a.* from registry_package_admissions a
join registry_package_versions p using (scope_id, manifest_sha256)
join registry_package_public_runs r on r.verification_id=a.verification_id and r.run_id=a.run_id
    and r.attestation_sha256=a.attestation_sha256 and r.project_key=p.project_key
    and r.commit=p.commit and r.toolchain=p.toolchain and r.source_lock_sha256=p.source_lock_sha256
join log_entries l on l.seq=a.log_entry_seq and l.verification_id=a.verification_id
    and l.attestation_sha256=a.attestation_sha256 and l.entry_sha256=a.log_entry_sha256
join log_heads h on h.seq=a.signed_head_seq and h.head=a.signed_head_sha256
    and h.key_id=a.head_key_id and h.signature=a.head_signature;

-- Append-only privileges and this per-version lock prevent adding a logical link to an
-- already sealed index. A different exact transport version can still be admitted.
create function registry_package_guard_link() returns trigger language plpgsql as $$
begin
    perform pg_advisory_xact_lock(hashtextextended('registry-package:' || new.manifest_sha256, 0));
    if tg_table_name = 'registry_package_coverage_views' then
        if exists(select 1 from registry_package_admissions a where a.scope_id=new.scope_id
                  and a.manifest_sha256=new.manifest_sha256 and a.transport_sha256=new.transport_sha256
                  and a.verification_id=new.verification_id) then
            raise exception 'registry package coverage is sealed' using errcode='23514';
        end if;
    elsif tg_table_name = 'registry_package_archives' then
        if exists(select 1 from registry_package_admissions a where a.scope_id=new.scope_id
                  and a.manifest_sha256=new.manifest_sha256 and a.transport_sha256=new.transport_sha256) then
            raise exception 'registry package transport is sealed' using errcode='23514';
        end if;
    elsif exists(select 1 from registry_package_admissions a where a.scope_id=new.scope_id
                and a.manifest_sha256=new.manifest_sha256) then
        raise exception 'registry package version is sealed' using errcode='23514';
    end if;
    return new;
end; $$;
create trigger registry_package_files_sealed before insert on registry_package_files for each row execute function registry_package_guard_link();
create trigger registry_package_views_sealed before insert on registry_package_module_views for each row execute function registry_package_guard_link();
create trigger registry_package_archives_sealed before insert on registry_package_archives for each row execute function registry_package_guard_link();
create trigger registry_package_coverage_views_sealed before insert on registry_package_coverage_views for each row execute function registry_package_guard_link();

create function registry_package_guard_admission() returns trigger language plpgsql as $$
begin
    perform pg_advisory_xact_lock(hashtextextended('registry-package:' || new.manifest_sha256, 0));
    if not exists(select 1 from registry_package_versions p
        join registry_package_public_runs r on r.verification_id=new.verification_id and r.run_id=new.run_id
        and r.attestation_sha256=new.attestation_sha256 and r.project_key=p.project_key and r.commit=p.commit
        and r.toolchain=p.toolchain and r.source_lock_sha256=p.source_lock_sha256
        join registry_package_transports t on t.scope_id=p.scope_id and t.manifest_sha256=p.manifest_sha256 and t.transport_sha256=new.transport_sha256
        join log_entries l on l.seq=new.log_entry_seq and l.verification_id=new.verification_id
            and l.attestation_sha256=new.attestation_sha256 and l.entry_sha256=new.log_entry_sha256
        join log_heads h on h.seq=new.signed_head_seq and h.head=new.signed_head_sha256
            and h.key_id=new.head_key_id and h.signature=new.head_signature
        where p.scope_id=new.scope_id and p.manifest_sha256=new.manifest_sha256
          and p.file_count=(select count(*) from registry_package_files f where f.scope_id=p.scope_id and f.manifest_sha256=p.manifest_sha256)
          and p.view_count=(select count(*) from registry_package_module_views m where m.scope_id=p.scope_id and m.manifest_sha256=p.manifest_sha256)
          and t.archive_count=(select count(*) from registry_package_archives a where a.scope_id=t.scope_id and a.manifest_sha256=t.manifest_sha256 and a.transport_sha256=t.transport_sha256)
          and 2*(p.view_count+1)=(select count(*) from registry_package_coverage_views x where x.scope_id=new.scope_id and x.manifest_sha256=new.manifest_sha256 and x.transport_sha256=new.transport_sha256 and x.verification_id=new.verification_id)) then
        raise exception 'public package current run or complete index differs' using errcode='23514';
    end if;
    return new;
end; $$;
create trigger registry_package_admission_current before insert on registry_package_admissions for each row execute function registry_package_guard_admission();

revoke all on registry_package_versions, registry_package_files, registry_package_module_views,
    registry_package_transports, registry_package_archives, registry_package_admissions, registry_package_coverage_views,
    registry_package_public_runs, registry_package_current_admissions
    from qed_web_access, qed_signer_access;
revoke update, delete on registry_package_versions, registry_package_files, registry_package_module_views,
    registry_package_transports, registry_package_archives, registry_package_admissions, registry_package_coverage_views
    from qed_worker_access;
revoke insert, update, delete on registry_package_public_runs, registry_package_current_admissions from qed_worker_access;
