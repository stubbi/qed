-- The archive writer can read committed release evidence without access to the underlying runs.
create view native_public_release_evidence with (security_barrier = true) as
select l.id as release_id, l.verification_id, l.revision, v.attestation, v.attestation_sha256
from native_releases l
join verifications v on v.id = l.verification_id and v.candidate_id = l.candidate_id
where v.result = 'pass' and v.runner = 'qed';

create table native_evidence_archive_receipts (
    release_id uuid primary key references native_releases(id),
    verification_id uuid not null references verifications(id),
    attestation_sha256 text not null check (attestation_sha256 ~ '^[0-9a-f]{64}$'),
    stored_sha256 text not null check (stored_sha256 ~ '^[0-9a-f]{64}$'),
    bucket text not null,
    bucket_key text not null,
    version_id text not null check (version_id not in ('', 'null')),
    retention_mode text not null check (retention_mode = 'COMPLIANCE'),
    retain_until timestamptz not null,
    recorded_at timestamptz not null default clock_timestamp(),
    check (retain_until > recorded_at)
);
