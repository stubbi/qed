-- Local synthetic source-cardinality experiment. Run only on a disposable test
-- database with psql -X -v ON_ERROR_STOP=1 -f scripts/bench/registry-profile-lookup.sql.
-- The temporary table has no connection to QED's production data or admissions.
create temp table profile_fixture(scope_id uuid, project_key text, commit text, toolchain text, profile text, manifest text);
insert into profile_fixture select '00000000-0000-0000-0000-000000000000','github.com/example/base',repeat('a',40),repeat('b',64),repeat(md5(i::text),2),repeat(md5((i+100000)::text),2) from generate_series(1,100000) s(i);
create index profile_fixture_source on profile_fixture(scope_id,project_key,commit,toolchain,manifest);
create index profile_fixture_exact on profile_fixture(scope_id,project_key,commit,toolchain,profile,manifest);
analyze profile_fixture;
set plan_cache_mode='force_generic_plan';
prepare naive(text) as select manifest from profile_fixture where scope_id='00000000-0000-0000-0000-000000000000' and project_key='github.com/example/base' and commit=repeat('a',40) and toolchain=repeat('b',64) and ($1 is null or ($1 ~ '^[0-9a-f]{64}$' and profile=$1)) order by manifest limit 2;
prepare exact(text) as with packages as not materialized (
 select manifest from profile_fixture where $1 is null and scope_id='00000000-0000-0000-0000-000000000000' and project_key='github.com/example/base' and commit=repeat('a',40) and toolchain=repeat('b',64)
 union all
 select manifest from profile_fixture where $1 ~ '^[0-9a-f]{64}$' and scope_id='00000000-0000-0000-0000-000000000000' and project_key='github.com/example/base' and commit=repeat('a',40) and toolchain=repeat('b',64) and profile=$1
) select manifest from packages order by manifest limit 2;
explain(analyze,buffers) execute naive(repeat(md5('100000'),2));
explain(analyze,buffers) execute exact(repeat(md5('100000'),2));
