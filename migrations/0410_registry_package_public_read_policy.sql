-- Only the trusted worker reconciles the active reviewed policy. Absence or disabled
-- means no delivery. The web process additionally supplies its own configured pins.
create table registry_package_active_policy (
    singleton boolean primary key check (singleton),
    enabled boolean not null,
    source_policy_sha256 text check (source_policy_sha256 ~ '^[0-9a-f]{64}$'),
    source_review_sha256 text[] not null check (cardinality(source_review_sha256)<=4096
        and array_position(source_review_sha256,null) is null
        and array_to_string(source_review_sha256,',') ~ '^([0-9a-f]{64}(,[0-9a-f]{64})*)?$'),
    store_id text check (store_id ~ '^[0-9a-f]{64}$'),
    signing_key_sha256 text check (signing_key_sha256 ~ '^[0-9a-f]{64}$'),
    check ((enabled and source_policy_sha256 is not null and store_id is not null and signing_key_sha256 is not null)
        or (not enabled and source_policy_sha256 is null and store_id is null and signing_key_sha256 is null and cardinality(source_review_sha256)=0))
);
create view registry_package_deliverable_admissions as
select a.*, p.store_id as active_store_id
from registry_package_current_admissions a
join registry_package_active_policy p on p.singleton and p.enabled
    and a.source_policy_sha256=p.source_policy_sha256 and a.source_review_sha256=any(p.source_review_sha256)
    and a.signing_key_sha256=p.signing_key_sha256
where a.scope_id='00000000-0000-0000-0000-000000000000';
revoke all on registry_package_active_policy, registry_package_deliverable_admissions from qed_web_access,qed_signer_access;
revoke delete on registry_package_active_policy from qed_worker_access;
revoke insert,update,delete on registry_package_deliverable_admissions from qed_worker_access;

-- Fixed exact logical selectors. No caller supplies a storage path, arbitrary scope, SQL,
-- or a selected version. Direct function calls cannot bypass the database's active policy.
create function registry_package_read_artifact(
    p_manifest text,p_transport text,p_kind text,p_arg1 text,p_arg2 text,p_arg3 text,p_arg4 text,
    p_policy text,p_reviews text[],p_store text,p_key text
) returns table(generation uuid,store_id text,sha256 text,bytes bigint,version_id text)
language sql stable security definer as $$
with eligible as materialized (
    select a.* from registry_package_deliverable_admissions a
    where a.manifest_sha256=p_manifest and a.transport_sha256=p_transport
      and a.source_policy_sha256=p_policy and cardinality(p_reviews)<=4096 and a.source_review_sha256=any(p_reviews)
      and a.active_store_id=p_store and a.signing_key_sha256=p_key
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

create function registry_package_read_archive_input(
    p_manifest text,p_transport text,p_lake_hash text,p_policy text,p_reviews text[],p_store text,p_key text
) returns table(input_hash text) language sql stable security definer as $$
select a.input_hash from registry_package_archives a
join registry_artifact_selections s on s.scope_id=a.scope_id and s.sha256=a.sha256 and s.bytes=a.bytes
where a.scope_id='00000000-0000-0000-0000-000000000000' and a.manifest_sha256=p_manifest and a.transport_sha256=p_transport
  and a.lake_hash=p_lake_hash and p_lake_hash ~ '^[0-9a-f]{16}$' and s.store_id=p_store
  and cardinality(p_reviews)<=4096 and exists(select 1 from registry_package_deliverable_admissions p
    where p.scope_id=a.scope_id and p.manifest_sha256=a.manifest_sha256 and p.transport_sha256=a.transport_sha256
      and p.source_policy_sha256=p_policy and p.source_review_sha256=any(p_reviews)
      and p.active_store_id=p_store and p.signing_key_sha256=p_key)
$$;

create function registry_package_read_source(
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
  and octet_length(p_project)<=769 and p_commit ~ '^[0-9a-f]{40}$' and p_toolchain ~ '^[0-9a-f]{64}$'
order by a.manifest_sha256,a.transport_sha256,a.verification_id
limit case when p_limit between 1 and 65 then p_limit else 0 end
$$;

create function registry_package_read_contains(
    p_build text,p_manifest text,p_transport text,p_policy text,p_reviews text[],p_store text,p_key text
) returns boolean language sql stable security definer as $$
select exists(select 1 from registry_package_deliverable_admissions a
join registry_package_versions p using(scope_id,manifest_sha256)
join registry_artifact_selections s on s.scope_id=p.scope_id and s.sha256=p.manifest_sha256 and s.bytes=p.manifest_bytes
where p.build_key=p_build and a.manifest_sha256=p_manifest and a.transport_sha256=p_transport
  and a.source_policy_sha256=p_policy and cardinality(p_reviews)<=4096 and a.source_review_sha256=any(p_reviews)
  and a.active_store_id=p_store and s.store_id=p_store and a.signing_key_sha256=p_key)
$$;

-- Install the trusted migration schema explicitly (tests use an isolated schema). pg_temp
-- must be last to prevent caller-created temporary objects shadowing protected relations.
do $$
declare s text:=current_schema(); f text;
begin
    foreach f in array array[
        'registry_package_read_artifact(text,text,text,text,text,text,text,text,text[],text,text)',
        'registry_package_read_archive_input(text,text,text,text,text[],text,text)',
        'registry_package_read_source(text,text,text,text,text[],text,text,bigint)',
        'registry_package_read_contains(text,text,text,text,text[],text,text)'
    ] loop
        execute format('alter function %I.%s set search_path to pg_catalog,%I,pg_temp',s,f,s);
        execute format('revoke all on function %I.%s from public,qed_signer_access',s,f);
        execute format('grant execute on function %I.%s to qed_web_access,qed_worker_access',s,f);
    end loop;
end $$;
