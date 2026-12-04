-- Add the public timestamp to the existing publisher view without changing its grants.
create or replace view native_public_release_evidence with (security_barrier = true) as
select l.id as release_id, l.verification_id, l.revision, v.attestation, v.attestation_sha256,
       l.published_at
from native_releases l
join verifications v on v.id = l.verification_id and v.candidate_id = l.candidate_id
where v.result = 'pass' and v.runner = 'qed';

create index native_releases_archive_order on native_releases (published_at, id);
