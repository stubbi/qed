-- Exact build-profile discovery. A previously admitted build from a different
-- verifier image must not create an ambiguity before the requested profile's
-- result is considered. The existing source reader remains available to older
-- images during rolling application updates.
create index registry_package_versions_source_profile on registry_package_versions
    (scope_id,project_key,commit,toolchain_manifest_sha256,build_profile_sha256,manifest_sha256);

create function registry_package_read_source_profile(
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
  and octet_length(p_project)<=769 and p_commit ~ '^[0-9a-f]{40}$' and p_toolchain ~ '^[0-9a-f]{64}$'
order by a.manifest_sha256,a.transport_sha256,a.verification_id
limit case when p_limit between 1 and 65 then p_limit else 0 end
$$;

-- Same current-policy intersection and confined search path as migration 0410.
do $$
declare s text:=current_schema(); f text:='registry_package_read_source_profile(text,text,text,text,text,text[],text,text,bigint)';
begin
    execute format('alter function %I.%s set search_path to pg_catalog,%I,pg_temp',s,f,s);
    execute format('revoke all on function %I.%s from public,qed_signer_access',s,f);
    execute format('grant execute on function %I.%s to qed_web_access,qed_worker_access',s,f);
end $$;
