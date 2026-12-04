create table native_collections (
    id uuid primary key default gen_random_uuid(),
    owner_id uuid not null references identities(id),
    account text not null,
    slug text not null,
    unique (owner_id, slug),
    unique (account, slug)
);

create table native_collection_releases (
    id uuid primary key default gen_random_uuid(),
    collection_id uuid not null references native_collections(id),
    version text not null,
    title text not null,
    notes text not null,
    published_at timestamptz not null default now(),
    unique (collection_id, version)
);

create index native_collection_release_history
    on native_collection_releases (collection_id, published_at desc, id desc);

create table native_collection_members (
    collection_release_id uuid not null references native_collection_releases(id),
    ordinal integer not null check (ordinal > 0),
    release_id uuid not null references native_releases(id),
    primary key (collection_release_id, ordinal),
    unique (collection_release_id, release_id)
);

create index native_collection_members_release
    on native_collection_members (release_id, collection_release_id);

create view native_public_releases as
select l.id, l.project, l.account, l.published_at, l.revision, v.attestation, l.results,
       v.finished_at as verified_at,
       coalesce((
           select r.result = 'fail' from verifications r
           where r.candidate_id = v.candidate_id and r.subject_sha256 = v.subject_sha256
             and r.environment_id = v.environment_id and r.runner = 'qed'
             and r.result in ('pass', 'fail')
           order by r.finished_at desc, r.id desc limit 1
       ), false) as withdrawn
from native_releases l
join verifications v on v.id = l.verification_id and v.candidate_id = l.candidate_id
where v.result = 'pass';
