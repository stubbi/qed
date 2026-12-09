-- Exact flattened, per-admission lineage. Existing independently admitted leaf captures
-- have zero dependencies. The trusted writer still validates the manifest graph, original
-- lock bytes, independent signatures and full coverage before writing any link.
alter table registry_package_admissions add column dependency_count integer not null default 0
    check(dependency_count between 0 and 5);
alter table registry_package_pending add column dependency_count integer not null default 0
    check(dependency_count between 0 and 5);

create table registry_package_admission_dependencies (
    scope_id uuid not null check(scope_id='00000000-0000-0000-0000-000000000000'),
    manifest_sha256 text not null,
    transport_sha256 text not null,
    verification_id uuid not null,
    ordinal integer not null check(ordinal between 0 and 4),
    child_manifest_sha256 text not null,
    child_transport_sha256 text not null,
    child_verification_id uuid not null check(child_verification_id<>verification_id),
    evidence jsonb not null check(jsonb_typeof(evidence)='object' and octet_length(evidence::text)<=8192),
    pin_name text generated always as (evidence->'pin'->>'name') stored not null,
    primary key(scope_id,verification_id,ordinal),
    unique(scope_id,verification_id,child_verification_id),
    unique(scope_id,verification_id,child_manifest_sha256),
    unique(scope_id,verification_id,pin_name),
    foreign key(scope_id,manifest_sha256,transport_sha256,verification_id)
        references registry_package_admissions(scope_id,manifest_sha256,transport_sha256,verification_id)
        deferrable initially deferred,
    foreign key(scope_id,child_manifest_sha256,child_transport_sha256,child_verification_id)
        references registry_package_admissions(scope_id,manifest_sha256,transport_sha256,verification_id)
);
create table registry_package_pending_dependencies (
    scope_id uuid not null check(scope_id='00000000-0000-0000-0000-000000000000'),
    verification_id uuid not null,
    attestation_sha256 text not null,
    ordinal integer not null check(ordinal between 0 and 4),
    child_manifest_sha256 text not null,
    child_transport_sha256 text not null,
    child_verification_id uuid not null check(child_verification_id<>verification_id),
    evidence jsonb not null check(jsonb_typeof(evidence)='object' and octet_length(evidence::text)<=8192),
    pin_name text generated always as (evidence->'pin'->>'name') stored not null,
    primary key(scope_id,verification_id,ordinal),
    unique(scope_id,verification_id,child_verification_id),
    unique(scope_id,verification_id,child_manifest_sha256),
    unique(scope_id,verification_id,pin_name),
    foreign key(scope_id,verification_id,attestation_sha256)
        references registry_package_pending(scope_id,verification_id,attestation_sha256) deferrable initially deferred,
    foreign key(scope_id,child_manifest_sha256,child_transport_sha256,child_verification_id)
        references registry_package_admissions(scope_id,manifest_sha256,transport_sha256,verification_id)
);
-- For trusted current-policy checks only. Public functions return no child rows.
create view registry_package_dependency_links as
select false as pending,scope_id,verification_id,ordinal,child_manifest_sha256,child_transport_sha256,child_verification_id,evidence,pin_name
from registry_package_admission_dependencies
union all
select true,scope_id,verification_id,ordinal,child_manifest_sha256,child_transport_sha256,child_verification_id,evidence,pin_name
from registry_package_pending_dependencies;

create view registry_package_base_current_admissions as
select a.* from registry_package_admissions a
join registry_package_versions p using (scope_id, manifest_sha256)
join registry_package_public_runs r on r.verification_id=a.verification_id and r.run_id=a.run_id
    and r.attestation_sha256=a.attestation_sha256 and r.project_key=p.project_key
    and r.commit=p.commit and r.toolchain=p.toolchain and r.source_lock_sha256=p.source_lock_sha256
join log_entries l on l.seq=a.log_entry_seq and l.verification_id=a.verification_id
    and l.attestation_sha256=a.attestation_sha256 and l.entry_sha256=a.log_entry_sha256
join log_heads h on h.seq=a.signed_head_seq and h.head=a.signed_head_sha256
    and h.key_id=a.head_key_id and h.signature=a.head_signature;

create view registry_package_base_current_pending as
select p.* from registry_package_pending p
join registry_package_public_runs r on r.verification_id=p.verification_id and r.run_id=p.run_id
    and r.attestation_sha256=p.attestation_sha256 and r.project_key=p.project_key and r.commit=p.commit
    and r.toolchain=p.toolchain and r.source_lock_sha256=p.source_lock_sha256
join log_entries l on l.seq=p.log_entry_seq and l.verification_id=p.verification_id
    and l.attestation_sha256=p.attestation_sha256 and l.entry_sha256=p.log_entry_sha256;

-- This is a nonrecursive bounded lookup of the original exact child admissions. The
-- complete flattened roster is immutable and validated at parent insertion. A child
-- must remain current both under the worker policy and the independently supplied pins.
create function registry_package_lineage_allowed(
    p_verification uuid,p_pending boolean,p_count integer,p_policy text,p_reviews text[],p_store text,p_key text
) returns boolean language sql stable as $$
select p_count between 0 and 5 and p_count=(
    select count(*) from registry_package_dependency_links d
    where d.scope_id='00000000-0000-0000-0000-000000000000' and d.verification_id=p_verification and d.pending=p_pending
) and (p_count=0 or (
    cardinality(p_reviews)<=4096 and not exists(
        select 1 from registry_package_dependency_links d
        where d.scope_id='00000000-0000-0000-0000-000000000000' and d.verification_id=p_verification and d.pending=p_pending
        and not exists(
            select 1 from registry_package_base_current_admissions a
            join registry_package_active_policy p on p.singleton and p.enabled
              and a.source_policy_sha256=p.source_policy_sha256 and a.source_review_sha256=any(p.source_review_sha256)
              and a.signing_key_sha256=p.signing_key_sha256 and p.store_id=p_store
            join registry_package_versions v using(scope_id,manifest_sha256)
            join registry_artifact_selections s on s.scope_id=v.scope_id and s.sha256=v.manifest_sha256 and s.bytes=v.manifest_bytes and s.store_id=p.store_id
            where a.scope_id=d.scope_id and a.manifest_sha256=d.child_manifest_sha256 and a.transport_sha256=d.child_transport_sha256
              and a.verification_id=d.child_verification_id and a.source_policy_sha256=p_policy and a.source_review_sha256=any(p_reviews)
              and a.signing_key_sha256=p_key
              -- The retained child head must already have existed before the parent
              -- verification's log entry. The exact parent entry is independently indexed.
              and a.signed_head_seq < (select l.seq from log_entries l where l.verification_id=p_verification)
        )
    )
))
$$;

-- Existing internal readers must also lose descendants under active policy withdrawal.
-- The pinned store/key of dependent selections must be current. Legacy leaves keep
-- their previous internal behavior; the public selectors still require both policies.
create or replace view registry_package_current_admissions as
select a.* from registry_package_base_current_admissions a
left join registry_package_active_policy p on p.singleton and p.enabled
where (a.dependency_count=0 or (a.source_policy_sha256=p.source_policy_sha256
    and a.source_review_sha256=any(p.source_review_sha256) and a.signing_key_sha256=p.signing_key_sha256))
  and registry_package_lineage_allowed(a.verification_id,false,a.dependency_count,
    a.source_policy_sha256,p.source_review_sha256,p.store_id,a.signing_key_sha256);
create or replace view registry_package_current_pending as
select a.* from registry_package_base_current_pending a
left join registry_package_active_policy p on p.singleton and p.enabled
where (a.dependency_count=0 or (a.source_policy_sha256=p.source_policy_sha256
    and a.source_review_sha256=any(p.source_review_sha256) and a.store_id=p.store_id))
  and registry_package_lineage_allowed(a.verification_id,true,a.dependency_count,
    a.source_policy_sha256,p.source_review_sha256,a.store_id,p.signing_key_sha256);

-- Bind every link to the exact original committed array in the parent attestation.
-- The Rust admission check has already authenticated and checked the package descriptor;
-- this guard prevents incomplete or substituted database index rows.
create function registry_package_committed_lineage(p_verification uuid) returns jsonb
language sql stable as $$
select case when count(*)=1 then coalesce((jsonb_agg(s->'outputs'->'registry_dependencies')->0),'null'::jsonb) else 'null'::jsonb end
from verifications v cross join lateral jsonb_array_elements(v.attestation->'steps') s
where v.id=p_verification and s->>'name'='build:registry-project' and s->>'counts'='true' and s->>'verdict'='ok'
$$;

create function registry_package_guard_dependency_link() returns trigger language plpgsql as $$
begin
    if tg_table_name='registry_package_pending_dependencies' then
        perform pg_advisory_xact_lock(hashtextextended('registry-pending:' || new.verification_id::text,0));
        if exists(select 1 from registry_package_pending a where a.verification_id=new.verification_id) then
            raise exception 'registry package pending dependency roster is sealed' using errcode='23514';
        end if;
    else
        perform pg_advisory_xact_lock(hashtextextended('registry-package:' || new.manifest_sha256,0));
        if exists(select 1 from registry_package_admissions a where a.verification_id=new.verification_id) then
            raise exception 'registry package admission dependency roster is sealed' using errcode='23514';
        end if;
    end if;
    if new.evidence is distinct from registry_package_committed_lineage(new.verification_id)->new.ordinal then
        raise exception 'registry dependency differs from sealed parent lineage' using errcode='23514';
    end if;
    return new;
end; $$;
create trigger registry_package_pending_dependency_sealed before insert on registry_package_pending_dependencies
for each row execute function registry_package_guard_dependency_link();
create trigger registry_package_admission_dependency_sealed before insert on registry_package_admission_dependencies
for each row execute function registry_package_guard_dependency_link();

create function registry_package_guard_dependency_roster() returns trigger language plpgsql as $$
declare is_pending boolean:=tg_table_name='registry_package_pending';
    roster jsonb; selected_store text; selected_key text; selected_reviews text[];
    parent_profile text; parent_toolchain text;
begin
    if is_pending then
        perform pg_advisory_xact_lock(hashtextextended('registry-pending:' || new.verification_id::text,0));
        selected_store:=new.store_id;
        parent_profile:=new.build_profile_sha256;
        parent_toolchain:=new.toolchain_manifest_sha256;
    else
        perform pg_advisory_xact_lock(hashtextextended('registry-package:' || new.manifest_sha256,0));
        select s.store_id,v.build_profile_sha256,v.toolchain_manifest_sha256 into strict selected_store,parent_profile,parent_toolchain
        from registry_package_versions v join registry_artifact_selections s
          on s.scope_id=v.scope_id and s.sha256=v.manifest_sha256 and s.bytes=v.manifest_bytes
        where v.scope_id=new.scope_id and v.manifest_sha256=new.manifest_sha256;
    end if;
    roster:=registry_package_committed_lineage(new.verification_id);
    -- Legacy v2 registry leaves did not emit a lineage array.
    if (roster='null'::jsonb and new.dependency_count<>0)
        or (roster<>'null'::jsonb and (jsonb_typeof(roster)<>'array' or jsonb_array_length(roster)<>new.dependency_count)) then
        raise exception 'registry dependency count differs from sealed parent lineage' using errcode='23514';
    end if;
    select p.signing_key_sha256,p.source_review_sha256 into selected_key,selected_reviews
    from registry_package_active_policy p where p.singleton and p.enabled and p.store_id=selected_store
      and p.source_policy_sha256=new.source_policy_sha256;
    if new.dependency_count>0 and (new.source_review_sha256=any(selected_reviews)) is distinct from true then
        raise exception 'registry dependency source policy differs' using errcode='23514';
    end if;
    if not is_pending then
        if new.dependency_count>0 and selected_key is distinct from new.signing_key_sha256 then
            raise exception 'registry dependency signing policy differs' using errcode='23514';
        end if;
    end if;
    if registry_package_lineage_allowed(new.verification_id,is_pending,new.dependency_count,
        new.source_policy_sha256,selected_reviews,selected_store,selected_key) is distinct from true then
        raise exception 'registry dependency roster is incomplete or ineligible' using errcode='23514';
    end if;
    if exists(
        select 1 from registry_package_dependency_links d
        join registry_package_admissions a on a.scope_id=d.scope_id and a.manifest_sha256=d.child_manifest_sha256
          and a.transport_sha256=d.child_transport_sha256 and a.verification_id=d.child_verification_id
        join registry_package_versions v on v.scope_id=a.scope_id and v.manifest_sha256=a.manifest_sha256
        where d.scope_id=new.scope_id and d.verification_id=new.verification_id and d.pending=is_pending
        and (d.ordinal>=new.dependency_count or d.evidence is distinct from roster->d.ordinal
            or new.log_entry_seq<=a.signed_head_seq
            or v.build_profile_sha256<>parent_profile or v.toolchain_manifest_sha256<>parent_toolchain
            or d.evidence->>'manifest_sha256' is distinct from a.manifest_sha256
            or d.evidence->>'transport_sha256' is distinct from a.transport_sha256
            or d.evidence->>'verification_id' is distinct from a.verification_id::text
            or d.evidence->>'build_key' is distinct from v.build_key
            or d.evidence->>'attestation_sha256' is distinct from a.attestation_sha256
            or d.evidence->'log_entry_seq' is distinct from to_jsonb(a.log_entry_seq)
            or d.evidence->>'log_entry_sha256' is distinct from a.log_entry_sha256
            or d.evidence->'signed_head_seq' is distinct from to_jsonb(a.signed_head_seq)
            or d.evidence->>'signed_head_sha256' is distinct from a.signed_head_sha256
            or d.evidence->>'signing_key_sha256' is distinct from a.signing_key_sha256
            or d.evidence->'pin'->>'commit' is distinct from v.commit
            or (case when d.evidence->'pin'->>'subdirectory'='' then d.evidence->'pin'->>'repository'
                else (d.evidence->'pin'->>'repository')||'//'||(d.evidence->'pin'->>'subdirectory') end) is distinct from v.project_key
            or exists(select 1 from registry_package_admission_dependencies nested
                where nested.scope_id=d.scope_id and nested.verification_id=d.child_verification_id
                and not exists(select 1 from registry_package_dependency_links flat
                    where flat.scope_id=d.scope_id and flat.verification_id=d.verification_id and flat.pending=d.pending
                    and flat.evidence#-'{pin,inherited}'#-'{pin,input_revision}'#-'{pin,scope}' = nested.evidence#-'{pin,inherited}'#-'{pin,input_revision}'#-'{pin,scope}'))
        )
    ) then
        raise exception 'registry flattened dependency identities differ' using errcode='23514';
    end if;
    return new;
end; $$;
create trigger registry_package_pending_dependency_roster before insert on registry_package_pending
for each row execute function registry_package_guard_dependency_roster();
create trigger registry_package_admission_dependency_roster before insert on registry_package_admissions
for each row execute function registry_package_guard_dependency_roster();

create or replace view registry_package_deliverable_admissions as
select a.scope_id,a.manifest_sha256,a.transport_sha256,a.verification_id,a.run_id,a.attestation_sha256,a.log_entry_seq,a.log_entry_sha256,a.signed_head_seq,a.signed_head_sha256,a.signing_key_sha256,a.head_key_id,a.head_signature,a.coverage_sha256,a.coverage_bytes,a.root_olean_sha256,a.root_olean_bytes,a.closure_sha256,a.spdx_id,a.source_policy_sha256,a.source_review_sha256,a.admitted_at, p.store_id as active_store_id, a.dependency_count
from registry_package_current_admissions a
join registry_package_active_policy p on p.singleton and p.enabled
    and a.source_policy_sha256=p.source_policy_sha256 and a.source_review_sha256=any(p.source_review_sha256)
    and a.signing_key_sha256=p.signing_key_sha256
where a.scope_id='00000000-0000-0000-0000-000000000000';

create or replace function registry_package_read_artifact(
    p_manifest text,p_transport text,p_kind text,p_arg1 text,p_arg2 text,p_arg3 text,p_arg4 text,
    p_policy text,p_reviews text[],p_store text,p_key text
) returns table(generation uuid,store_id text,sha256 text,bytes bigint,version_id text)
language sql stable security definer as $$
with eligible as materialized (
    select a.* from registry_package_deliverable_admissions a
    where a.manifest_sha256=p_manifest and a.transport_sha256=p_transport
      and a.source_policy_sha256=p_policy and cardinality(p_reviews)<=4096 and a.source_review_sha256=any(p_reviews)
      and a.active_store_id=p_store and a.signing_key_sha256=p_key
      and registry_package_lineage_allowed(a.verification_id,false,a.dependency_count,p_policy,p_reviews,p_store,p_key)
      and p_manifest ~ '^[0-9a-f]{64}$' and p_transport ~ '^[0-9a-f]{64}$'
      and octet_length(p_arg1)<=4096 and octet_length(p_arg2)<=512
      and octet_length(p_arg3)<=512 and octet_length(p_arg4)<=512
), logical as (
 select p.manifest_sha256 as sha256,p.manifest_bytes as bytes from registry_package_versions p where p.scope_id='00000000-0000-0000-0000-000000000000' and p.manifest_sha256=p_manifest and p_kind='manifest'
 union all select p.source_tree_sha256,p.source_tree_bytes from registry_package_versions p where p.scope_id='00000000-0000-0000-0000-000000000000' and p.manifest_sha256=p_manifest and p_kind='source'
 union all select p.toolchain_manifest_sha256,p.toolchain_manifest_bytes from registry_package_versions p where p.scope_id='00000000-0000-0000-0000-000000000000' and p.manifest_sha256=p_manifest and p_kind='toolchain'
 union all select p.build_profile_sha256,p.build_profile_bytes from registry_package_versions p where p.scope_id='00000000-0000-0000-0000-000000000000' and p.manifest_sha256=p_manifest and p_kind='profile'
 union all select f.sha256,f.bytes from registry_package_files f where f.scope_id='00000000-0000-0000-0000-000000000000' and f.manifest_sha256=p_manifest and p_kind='file' and f.path=p_arg1
 union all select v.sha256,v.bytes from registry_package_module_views v where v.scope_id='00000000-0000-0000-0000-000000000000' and v.manifest_sha256=p_manifest and p_kind='view' and v.module=p_arg1
 union all select t.transport_sha256,t.transport_bytes from registry_package_transports t where t.scope_id='00000000-0000-0000-0000-000000000000' and t.manifest_sha256=p_manifest and t.transport_sha256=p_transport and p_kind='transport'
 union all select t.mapping_sha256,t.mapping_bytes from registry_package_transports t where t.scope_id='00000000-0000-0000-0000-000000000000' and t.manifest_sha256=p_manifest and t.transport_sha256=p_transport and p_kind='mapping'
 union all select a.sha256,a.bytes from registry_package_archives a where a.scope_id='00000000-0000-0000-0000-000000000000' and a.manifest_sha256=p_manifest and a.transport_sha256=p_transport and p_kind='archive' and a.input_hash=p_arg1 and a.lake_hash=p_arg2
 union all select a.coverage_sha256,a.coverage_bytes from eligible a where p_kind='coverage' and a.verification_id::text=p_arg1 and a.attestation_sha256=p_arg2
 union all select a.root_olean_sha256,a.root_olean_bytes from eligible a where p_kind='root' and a.verification_id::text=p_arg1 and a.attestation_sha256=p_arg2
 union all select v.sha256,v.bytes from registry_package_coverage_views v join eligible a using(scope_id,manifest_sha256,transport_sha256,verification_id) where p_kind='coverage-view' and a.verification_id::text=p_arg1 and a.attestation_sha256=p_arg2 and v.observer=p_arg3 and v.target=p_arg4
)
select s.generation,s.store_id,s.sha256,s.bytes,s.version_id from logical l join registry_artifact_selections s
    on s.scope_id='00000000-0000-0000-0000-000000000000' and s.sha256=l.sha256 and s.bytes=l.bytes
where s.store_id=p_store and exists(select 1 from eligible)
$$;

create or replace function registry_package_read_archive_input(
    p_manifest text,p_transport text,p_lake_hash text,p_policy text,p_reviews text[],p_store text,p_key text
) returns table(input_hash text) language sql stable security definer as $$
select a.input_hash from registry_package_archives a
join registry_artifact_selections s on s.scope_id=a.scope_id and s.sha256=a.sha256 and s.bytes=a.bytes
where a.scope_id='00000000-0000-0000-0000-000000000000' and a.manifest_sha256=p_manifest and a.transport_sha256=p_transport
  and a.lake_hash=p_lake_hash and p_lake_hash ~ '^[0-9a-f]{16}$' and s.store_id=p_store
  and cardinality(p_reviews)<=4096 and exists(select 1 from registry_package_deliverable_admissions p
    where p.scope_id=a.scope_id and p.manifest_sha256=a.manifest_sha256 and p.transport_sha256=a.transport_sha256
      and p.source_policy_sha256=p_policy and p.source_review_sha256=any(p_reviews)
      and p.active_store_id=p_store and p.signing_key_sha256=p_key
      and registry_package_lineage_allowed(p.verification_id,false,p.dependency_count,p_policy,p_reviews,p_store,p_key))
$$;

create or replace function registry_package_read_source(
    p_project text,p_commit text,p_toolchain text,p_policy text,p_reviews text[],p_store text,p_key text,p_limit bigint
) returns table(build_key text,manifest_sha256 text,transport_sha256 text,verification_id uuid,run_id uuid,finished_at text,
    attestation_sha256 text,coverage_sha256 text,log_entry_seq bigint,log_entry_sha256 text,
    signed_head_seq bigint,signed_head_sha256 text,signing_key_sha256 text)
language sql stable security definer as $$
select p.build_key,a.manifest_sha256,a.transport_sha256,a.verification_id,a.run_id,v.attestation->'run'->>'finished_at',a.attestation_sha256,a.coverage_sha256,
    a.log_entry_seq,a.log_entry_sha256,a.signed_head_seq,a.signed_head_sha256,a.signing_key_sha256
from registry_package_versions p join registry_package_deliverable_admissions a using(scope_id,manifest_sha256)
join verifications v on v.id=a.verification_id
join registry_artifact_selections s on s.scope_id=p.scope_id and s.sha256=p.manifest_sha256 and s.bytes=p.manifest_bytes
where p.scope_id='00000000-0000-0000-0000-000000000000' and p.project_key=p_project and p.commit=p_commit
  and p.toolchain_manifest_sha256=p_toolchain and a.source_policy_sha256=p_policy
  and cardinality(p_reviews)<=4096 and a.source_review_sha256=any(p_reviews)
  and a.active_store_id=p_store and s.store_id=p_store and a.signing_key_sha256=p_key
  and registry_package_lineage_allowed(a.verification_id,false,a.dependency_count,p_policy,p_reviews,p_store,p_key)
  and octet_length(p_project)<=769 and p_commit ~ '^[0-9a-f]{40}$' and p_toolchain ~ '^[0-9a-f]{64}$'
order by a.manifest_sha256,a.transport_sha256,a.verification_id
limit case when p_limit between 1 and 65 then p_limit else 0 end
$$;

create or replace function registry_package_read_contains(
    p_build text,p_manifest text,p_transport text,p_policy text,p_reviews text[],p_store text,p_key text
) returns boolean language sql stable security definer as $$
select exists(select 1 from registry_package_deliverable_admissions a
join registry_package_versions p using(scope_id,manifest_sha256)
join registry_artifact_selections s on s.scope_id=p.scope_id and s.sha256=p.manifest_sha256 and s.bytes=p.manifest_bytes
where p.build_key=p_build and a.manifest_sha256=p_manifest and a.transport_sha256=p_transport
  and a.source_policy_sha256=p_policy and cardinality(p_reviews)<=4096 and a.source_review_sha256=any(p_reviews)
  and a.active_store_id=p_store and s.store_id=p_store and a.signing_key_sha256=p_key
  and registry_package_lineage_allowed(a.verification_id,false,a.dependency_count,p_policy,p_reviews,p_store,p_key))
$$;

create or replace function registry_package_read_source_profile(
    p_project text,p_commit text,p_toolchain text,p_profile text,p_policy text,p_reviews text[],p_store text,p_key text,p_limit bigint
) returns table(build_key text,build_profile_sha256 text,manifest_sha256 text,transport_sha256 text,verification_id uuid,run_id uuid,finished_at text,
    attestation_sha256 text,coverage_sha256 text,log_entry_seq bigint,log_entry_sha256 text,
    signed_head_seq bigint,signed_head_sha256 text,signing_key_sha256 text)
language sql stable security definer as $$
-- Separate the unfiltered and exact branches so a generic prepared plan can use
-- the exact profile index instead of filtering every version for the source.
with packages as not materialized (
    select * from registry_package_versions where p_profile is null
      and scope_id='00000000-0000-0000-0000-000000000000' and project_key=p_project and commit=p_commit
      and toolchain_manifest_sha256=p_toolchain
    union all
    select * from registry_package_versions where p_profile ~ '^[0-9a-f]{64}$'
      and scope_id='00000000-0000-0000-0000-000000000000' and project_key=p_project and commit=p_commit
      and toolchain_manifest_sha256=p_toolchain and build_profile_sha256=p_profile
)
select p.build_key,p.build_profile_sha256,a.manifest_sha256,a.transport_sha256,a.verification_id,a.run_id,v.attestation->'run'->>'finished_at',a.attestation_sha256,a.coverage_sha256,
    a.log_entry_seq,a.log_entry_sha256,a.signed_head_seq,a.signed_head_sha256,a.signing_key_sha256
from packages p join registry_package_deliverable_admissions a using(scope_id,manifest_sha256)
join verifications v on v.id=a.verification_id
join registry_artifact_selections s on s.scope_id=p.scope_id and s.sha256=p.manifest_sha256 and s.bytes=p.manifest_bytes
where a.source_policy_sha256=p_policy
  and cardinality(p_reviews)<=4096 and a.source_review_sha256=any(p_reviews)
  and a.active_store_id=p_store and s.store_id=p_store and a.signing_key_sha256=p_key
  and registry_package_lineage_allowed(a.verification_id,false,a.dependency_count,p_policy,p_reviews,p_store,p_key)
  and octet_length(p_project)<=769 and p_commit ~ '^[0-9a-f]{40}$' and p_toolchain ~ '^[0-9a-f]{64}$'
order by a.manifest_sha256,a.transport_sha256,a.verification_id
limit case when p_limit between 1 and 65 then p_limit else 0 end
$$;

-- New tables and helpers are private to the trusted writer. Fixed public readers retain
-- their fixed signatures; reassert the execute grants and confined search paths.
revoke all on registry_package_admission_dependencies,registry_package_pending_dependencies,
    registry_package_dependency_links,registry_package_base_current_admissions,registry_package_base_current_pending
    from public,qed_web_access,qed_signer_access;
revoke update,delete on registry_package_admission_dependencies,registry_package_pending_dependencies from qed_worker_access;
revoke insert,update,delete on registry_package_dependency_links,registry_package_base_current_admissions,registry_package_base_current_pending from qed_worker_access;

do $$
declare s text:=current_schema(); f text;
begin
    foreach f in array array[
        'registry_package_read_artifact(text,text,text,text,text,text,text,text,text[],text,text)',
        'registry_package_read_archive_input(text,text,text,text,text[],text,text)',
        'registry_package_read_source(text,text,text,text,text[],text,text,bigint)',
        'registry_package_read_contains(text,text,text,text,text[],text,text)',
        'registry_package_read_source_profile(text,text,text,text,text,text[],text,text,bigint)'
    ] loop
        execute format('alter function %I.%s set search_path to pg_catalog,%I,pg_temp',s,f,s);
        execute format('revoke all on function %I.%s from public,qed_signer_access',s,f);
        execute format('grant execute on function %I.%s to qed_web_access,qed_worker_access',s,f);
    end loop;
    foreach f in array array[
        'registry_package_lineage_allowed(uuid,boolean,integer,text,text[],text,text)',
        'registry_package_committed_lineage(uuid)',
        'registry_package_guard_dependency_link()',
        'registry_package_guard_dependency_roster()'
    ] loop
        execute format('alter function %I.%s set search_path to pg_catalog,%I,pg_temp',s,f,s);
        execute format('revoke all on function %I.%s from public,qed_web_access,qed_signer_access',s,f);
        execute format('grant execute on function %I.%s to qed_worker_access',s,f);
    end loop;
end $$;
