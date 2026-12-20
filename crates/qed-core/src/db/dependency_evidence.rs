//! Held reads of a sealed verification behind an exact module or public repository project.
//! This is evidence retrieval only. It does not validate any module-view coverage or authorize
//! dependency admission or reuse. There are no runtime, API or worker callers.

use ed25519_dalek::VerifyingKey;
use serde::Deserialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::attestation::{Attestation, SCHEMA, Subject};
use crate::log::{
    Entry, InclusionError, InclusionTarget, MAX_INCLUSION_SUFFIX, SignedHead, VerifiedInclusion,
    verify_inclusion,
};
use crate::module::is_sha256;
use crate::project::RepoId;
use crate::run::{RunResult, StepKind, StepVerdict};

/// Initial held retrieval bound on PostgreSQL's JSON text representation. It is not a measured
/// limit or a restriction on what QED can verify. A larger attestation needs another read path.
pub const MAX_ATTESTATION_BYTES: i64 = 4 * 1024 * 1024;

/// An immutable record, never a preferred/latest lookup. All three coordinates must agree.
pub struct EvidenceRequest<'a> {
    pub module_key: &'a str,
    pub verification_id: Uuid,
    pub attestation_sha256: &'a str,
}

/// A public repository project's exact immutable verification, without a v1 module locator.
pub struct PublicProjectEvidenceRequest<'a> {
    pub verification_id: Uuid,
    pub attestation_sha256: &'a str,
}

/// The scope under which this particular record was read, at the time of the snapshot.
/// This is retained context, not a transferable authorization token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceScope {
    Public,
    Private(Uuid),
}

/// A retrieved attestation from a finished QED-operated passing run, with exact authenticated log
/// inclusion under the caller's pinned key. The module key is a record locator only. The
/// attestation and suffix remain available for independently repeating their verification.
/// Keep this value within the caller's authorized scope; it is not a public API response.
pub struct AuthorizedLogEvidence {
    verification_id: Uuid,
    module_key: String,
    scope: EvidenceScope,
    attestation: Attestation,
    suffix: Vec<Entry>,
    inclusion: VerifiedInclusion,
}

impl AuthorizedLogEvidence {
    pub fn verification_id(&self) -> Uuid {
        self.verification_id
    }

    pub fn module_key(&self) -> &str {
        &self.module_key
    }

    pub fn scope(&self) -> EvidenceScope {
        self.scope
    }

    pub fn attestation(&self) -> &Attestation {
        &self.attestation
    }

    pub fn suffix(&self) -> &[Entry] {
        &self.suffix
    }

    pub fn inclusion(&self) -> &VerifiedInclusion {
        &self.inclusion
    }
}

/// Exact public repository project evidence. The scope intersection was checked at the
/// read snapshot. It does not establish package eligibility, module coverage or reuse.
pub struct PublicProjectLogEvidence {
    verification_id: Uuid,
    attestation: Attestation,
    suffix: Vec<Entry>,
    inclusion: VerifiedInclusion,
}

impl PublicProjectLogEvidence {
    pub fn verification_id(&self) -> Uuid {
        self.verification_id
    }

    pub fn attestation(&self) -> &Attestation {
        &self.attestation
    }

    pub fn suffix(&self) -> &[Entry] {
        &self.suffix
    }

    pub fn inclusion(&self) -> &VerifiedInclusion {
        &self.inclusion
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EvidenceError {
    #[error("stored evidence exceeds the held retrieval bound")]
    Bound,
    #[error("the stored attestation is not the exact sealed passing QED run")]
    Attestation,
    #[error("the exact verification has no valid log entry")]
    MissingEntry,
    #[error("no signed head covers the exact entry")]
    Unsigned,
    #[error(transparent)]
    Inclusion(#[from] InclusionError),
    #[error("could not read the evidence")]
    Database(#[from] sqlx::Error),
}

#[derive(FromRow)]
struct StoredVerification {
    owner_id: Option<Uuid>,
    attestation: Option<Value>,
    run_id: Uuid,
    kind: String,
    environment_id: Option<String>,
    subject_sha256: Option<String>,
    seq: Option<i64>,
    entry_sha256: Option<String>,
    log_attestation_sha256: Option<String>,
    head_seq: Option<i64>,
    head: Option<String>,
    key_id: Option<String>,
    signature: Option<String>,
    suffix: Value,
}

#[derive(FromRow)]
struct StoredProjectVerification {
    #[sqlx(flatten)]
    common: StoredVerification,
    candidate_source: Option<String>,
    candidate_external_id: Option<String>,
    repository_url: Option<String>,
    repository_key: Option<String>,
    build_commit: Option<String>,
    build_toolchain: Option<String>,
    build_manifest: Option<String>,
    environment_toolchain: Option<String>,
    environment_packages: Option<Value>,
}

// Both reads use the same four leading parameters: exact verification ID, sealed digest,
// attestation bound and suffix bound. Keep the bounded evidence projection, matching run and
// signed log selection identical. Each materialized `exact` CTE is the authorization boundary.
macro_rules! sealed_fields {
    () => {
        "case when octet_length(v.attestation::text) <= $3 then v.attestation end as attestation,
            r.id as run_id, v.kind,
            case when octet_length(v.environment_id) <= 512 then v.environment_id end as environment_id,
            case when octet_length(v.subject_sha256) = 64 then v.subject_sha256 end as subject_sha256,
            le.seq,
            case when octet_length(le.entry_sha256) = 64 then le.entry_sha256 end as entry_sha256,
            case when octet_length(le.attestation_sha256) = 64 then le.attestation_sha256 end as log_attestation_sha256"
    };
}

macro_rules! matching_run {
    () => {
        "join runs r on r.id = v.run_id and r.verification_id = v.id and r.state = 'finished'
          and r.runner = 'qed' and r.result = 'pass' and r.visibility = v.visibility
          and r.candidate_id is not distinct from v.candidate_id
          and r.environment_id = v.environment_id and r.subject_sha256 = v.subject_sha256
          and r.kind = v.kind"
    };
}

macro_rules! signed_tail {
    () => {
        "     select exact.*, signed.seq as head_seq, signed.head, signed.key_id, signed.signature,
            entries.suffix
     from exact
     left join lateral (
         -- Do not filter malformed heads before selecting the nearest covering row.
         select seq, case when octet_length(head) = 64 then head end as head,
                case when octet_length(key_id) = 24 then key_id end as key_id,
                case when octet_length(signature) = 88 then signature end as signature
         from log_heads where seq >= exact.seq order by seq limit 1
     ) signed on true
     cross join lateral (
         select coalesce(jsonb_agg(to_jsonb(e) order by e.seq), '[]'::jsonb) as suffix
         from (
             -- Reject the range before collecting entries. CASE guards the subtraction.
             select seq, case when octet_length(prev) = 64 then prev end as prev,
                    case when octet_length(attestation_sha256) = 64 then attestation_sha256 end as attestation_sha256,
                    case when octet_length(entry_sha256) = 64 then entry_sha256 end as entry_sha256
             from log_entries
             where seq between exact.seq and signed.seq
               and case when exact.seq > 0 and signed.seq >= exact.seq
                        then signed.seq - exact.seq < $4 else false end
             order by seq limit $4
         ) e
     ) entries"
    };
}

// Repeat the authorization intersection in SQL, rather than calling the display lookup followed
// by its unscoped attestation helper. The worker does not populate v.owner_id or r.owner_id;
// the immutable module record owner, candidate owner and batch owner are the relevant bindings.
// Existing private native-source records are deliberately outside this batch-pilot reader.
// As in KeyVerification, bound the public and owner-specific key ranges before joining evidence.
const MODULE_EXACT_SQL: &str = concat!(
    "with matched_modules as materialized (
       (select verification_id, attestation_sha256, environment_id, visibility, owner_id
        from module_records where key = $5 and owner_id is null
          and verification_id = $1 and attestation_sha256 = $2 limit 1)
       union all
       (select verification_id, attestation_sha256, environment_id, visibility, owner_id
        from module_records where key = $5 and owner_id = $6
          and verification_id = $1 and attestation_sha256 = $2 limit 1)
     ), exact as materialized (
       select m.owner_id, ",
    sealed_fields!(),
    "
     from matched_modules m
     join verifications v on v.id = m.verification_id and v.attestation_sha256 = m.attestation_sha256
     ",
    matching_run!(),
    "
     left join candidates c on c.id = v.candidate_id
     left join builds build on build.id = v.build_id
     left join projects bp on bp.id = build.project_id
     left join projects cp on cp.id = c.project_id
     left join log_entries le on le.verification_id = v.id
     where m.environment_id = v.environment_id and v.runner = 'qed' and v.result = 'pass'
       and (
           (m.owner_id is null and m.visibility = 'public' and v.visibility = 'public'
            and (v.candidate_id is null or c.visibility = 'public')
            and (v.build_id is null or (build.visibility = 'public' and bp.visibility = 'public'))
            and (c.project_id is null or cp.visibility = 'public')
            and not exists (select 1 from verification_batch_items i
                            where i.candidate_id = v.candidate_id)
            and not exists (select 1 from verification_batch_items i
                            where i.job_id = r.job_id))
           or
           (m.owner_id = $6 and m.visibility = 'private' and v.visibility = 'private'
            and c.visibility = 'private' and c.owner_id = $6
            and (v.owner_id is null or v.owner_id = $6)
            and (r.owner_id is null or r.owner_id = $6)
            and exists (
                select 1 from verification_batch_items i
                join verification_batches b on b.id = i.batch_id and b.owner_id = $6
                join jobs j on j.id = i.job_id and j.state = 'done'
                where i.candidate_id = c.id and i.job_id = r.job_id))
       )
     limit 1)
",
    signed_tail!()
);

// A repository project's candidate and build must refer to the same public project. None of
// these joins selects by preferred build, candidate status or a v1 module. A private batch
// association on either foreign key makes the row ineligible, regardless of visibility flags.
const PROJECT_EXACT_SQL: &str = concat!(
    "with exact as materialized (
       select v.owner_id, ",
    sealed_fields!(),
    ", case when octet_length(c.source_id) <= 512 then c.source_id end as candidate_source,
            case when octet_length(c.external_id) <= 4096 then c.external_id end as candidate_external_id,
            case when octet_length(p.repo_url) <= 4096 then p.repo_url end as repository_url,
            case when octet_length(p.repo_key) <= 4096 then p.repo_key end as repository_key,
            case when octet_length(build.commit) = 40 then build.commit end as build_commit,
            case when octet_length(build.toolchain) <= 512 then build.toolchain end as build_toolchain,
            case when octet_length(build.manifest_sha256) = 64 then build.manifest_sha256 end as build_manifest,
            case when octet_length(e.toolchain) <= 512 then e.toolchain end as environment_toolchain,
            case when octet_length(e.packages::text) <= 1048576 then e.packages end as environment_packages
       from verifications v ",
    matching_run!(),
    " join candidates c on c.id = v.candidate_id and c.kind = 'build' and c.visibility = 'public' and c.owner_id is null
       join builds build on build.id = v.build_id and build.visibility = 'public'
            and build.project_id = c.project_id and build.environment_id = v.environment_id
       join projects p on p.id = build.project_id and p.visibility = 'public' and p.owner_id is null
       join environments e on e.id = v.environment_id
       left join log_entries le on le.verification_id = v.id
       where v.id = $1 and v.attestation_sha256 = $2
         and v.kind = 'project' and v.runner = 'qed' and v.result = 'pass'
         and v.visibility = 'public' and v.owner_id is null and r.owner_id is null
         and r.finished_at is not null
         and c.source_id not in ('native', 'verification-requests')
         and v.attestation->'subject'->>'kind' = 'project'
         and not (v.attestation ? 'research_dependency')
         and not exists (select 1 from verification_batch_items i where i.candidate_id = v.candidate_id)
         and not exists (select 1 from verification_batch_items i where i.job_id = r.job_id)
       limit 1) ",
    signed_tail!()
);

/// Retrieve the exact record visible to `trusted_viewer` (None selects independent public
/// records only). The caller has already authenticated and resolved this identity, if present,
/// and pinned an authorized log key. Never take either from request parameters or the evidence
/// itself. A missing, inaccessible or ineligible record returns None without returning its
/// attestation or log evidence. The single read statement keeps ownership and the evidence selection
/// consistent at the time of this lookup; it cannot grant future access or latest-head authority.
///
/// An invalid nearest covering head is an error. Never search for a more convenient head, a
/// different verification, or a database-supplied key. No coverage or reuse inference follows.
/// Use the service's statement-timeout-configured pool (db::connect). This read has no automatic
/// retries. An authorized caller can repeat the same exact lookup once a legitimate head exists.
pub async fn authorized_log_evidence(
    pool: &PgPool,
    trusted_viewer: Option<Uuid>,
    request: &EvidenceRequest<'_>,
    trusted_key: &VerifyingKey,
) -> Result<Option<AuthorizedLogEvidence>, EvidenceError> {
    if !is_sha256(request.module_key) || !is_sha256(request.attestation_sha256) {
        return Ok(None);
    }
    // A single statement gives one MVCC snapshot without spanning a pooled transaction or
    // extra round trips. The authorized exact row is the materialized input to the log reads.
    let stored: Option<StoredVerification> = sqlx::query_as(MODULE_EXACT_SQL)
        .bind(request.verification_id)
        .bind(request.attestation_sha256)
        .bind(MAX_ATTESTATION_BYTES)
        .bind(MAX_INCLUSION_SUFFIX as i64)
        .bind(request.module_key)
        .bind(trusted_viewer)
        .fetch_optional(pool)
        .await?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    let attestation = checked_attestation(&stored, request.attestation_sha256)?;
    let scope = stored
        .owner_id
        .map_or(EvidenceScope::Public, EvidenceScope::Private);
    let (suffix, inclusion) = checked_inclusion(stored, request.attestation_sha256, trusted_key)?;
    Ok(Some(AuthorizedLogEvidence {
        verification_id: request.verification_id,
        module_key: request.module_key.to_owned(),
        scope,
        attestation,
        suffix,
        inclusion,
    }))
}

/// Retrieve a public repository project's exact passing QED attestation and bounded signed
/// inclusion under an independently pinned key. Ineligible records return None. The sealed
/// source, repository directory, build and environment must agree with the current public
/// registry bindings. The caller uses the same statement-timeout pool as the module reader.
/// This never establishes package admission, complete module coverage or a preferred build.
pub async fn public_project_log_evidence(
    pool: &PgPool,
    request: &PublicProjectEvidenceRequest<'_>,
    trusted_key: &VerifyingKey,
) -> Result<Option<PublicProjectLogEvidence>, EvidenceError> {
    if !is_sha256(request.attestation_sha256) {
        return Ok(None);
    }
    let stored: Option<StoredProjectVerification> = sqlx::query_as(PROJECT_EXACT_SQL)
        .bind(request.verification_id)
        .bind(request.attestation_sha256)
        .bind(MAX_ATTESTATION_BYTES)
        .bind(MAX_INCLUSION_SUFFIX as i64)
        .fetch_optional(pool)
        .await?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    let attestation = checked_attestation(&stored.common, request.attestation_sha256)?;
    checked_project(&stored, &attestation)?;
    let (suffix, inclusion) =
        checked_inclusion(stored.common, request.attestation_sha256, trusted_key)?;
    Ok(Some(PublicProjectLogEvidence {
        verification_id: request.verification_id,
        attestation,
        suffix,
        inclusion,
    }))
}

fn checked_project(
    stored: &StoredProjectVerification,
    attestation: &Attestation,
) -> Result<(), EvidenceError> {
    let Subject::Project(subject) = &attestation.subject else {
        return Err(EvidenceError::Attestation);
    };
    if subject.repo.len() > 4096 {
        return Err(EvidenceError::Attestation);
    }
    let repo = RepoId::parse(&subject.repo).map_err(|_| EvidenceError::Attestation)?;
    let project = match &subject.path {
        Some(path) => repo
            .in_directory(path)
            .map_err(|_| EvidenceError::Attestation)?,
        None => repo.clone(),
    };
    let stored_repo = stored
        .repository_url
        .as_deref()
        .and_then(|url| RepoId::parse(url).ok());
    let exact_commit = subject.commit.len() == 40
        && subject
            .commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    // The actual repository verifier records the fetched Git HEAD and the
    // source configuration under this counted step. The requested subject
    // alone does not establish that the checkout matched its pins.
    let mut fetches = attestation
        .steps
        .iter()
        .filter(|s| s.name == "fetch:source");
    let fetch = fetches.next().ok_or(EvidenceError::Attestation)?;
    let output = |name: &str| fetch.outputs.get(name).and_then(Value::as_str);
    let path_matches = match &subject.path {
        Some(path) => output("path") == Some(path.as_str()),
        None => !fetch.outputs.contains_key("path"),
    };
    if fetches.next().is_some()
        || fetch.kind != StepKind::Fetch
        || !fetch.counts
        || fetch.verdict != StepVerdict::Ok
        || fetch.exit_code != Some(0)
        || fetch.signal.is_some()
        || output("commit") != Some(&subject.commit)
        || output("lean_toolchain") != Some(&subject.toolchain_file)
        || output("manifest_sha256") != Some(&subject.manifest_sha256)
        || !path_matches
    {
        return Err(EvidenceError::Attestation);
    }
    let packages = serde_json::to_value(&attestation.environment.packages)
        .map_err(|_| EvidenceError::Attestation)?;
    if stored.common.owner_id.is_some()
        || attestation.research_dependency.is_some()
        || !exact_commit
        || !is_sha256(&subject.manifest_sha256)
        || stored.candidate_source.as_deref() != Some(&subject.source)
        || stored.candidate_external_id.as_deref() != Some(&subject.external_id)
        || stored.repository_key.as_deref() != Some(project.key())
        || stored_repo.as_ref().map(RepoId::key) != Some(repo.key())
        || stored.build_commit.as_deref() != Some(&subject.commit)
        || stored.build_manifest.as_deref() != Some(&subject.manifest_sha256)
        || subject.toolchain_file != attestation.environment.toolchain
        || stored.build_toolchain.as_deref() != Some(&attestation.environment.toolchain)
        || stored.environment_toolchain.as_deref() != Some(&attestation.environment.toolchain)
        || stored.environment_packages.as_ref() != Some(&packages)
    {
        return Err(EvidenceError::Attestation);
    }
    Ok(())
}

fn checked_inclusion(
    stored: StoredVerification,
    attestation_sha256: &str,
    trusted_key: &VerifyingKey,
) -> Result<(Vec<Entry>, VerifiedInclusion), EvidenceError> {
    let seq = stored
        .seq
        .filter(|s| *s > 0)
        .ok_or(EvidenceError::MissingEntry)?;
    let target = InclusionTarget {
        seq: seq as u64,
        attestation_sha256: attestation_sha256.to_owned(),
        entry_sha256: stored
            .entry_sha256
            .clone()
            .ok_or(EvidenceError::MissingEntry)?,
    };
    if stored.log_attestation_sha256.as_deref() != Some(attestation_sha256) {
        return Err(EvidenceError::MissingEntry);
    }
    let head = covering_head(&stored)?;
    let count = head
        .seq
        .checked_sub(target.seq)
        .and_then(|n| n.checked_add(1))
        .ok_or(InclusionError::Sequence)?;
    if count > MAX_INCLUSION_SUFFIX as u64 {
        return Err(EvidenceError::Bound);
    }
    let suffix = checked_suffix(stored.suffix)?;
    let inclusion = verify_inclusion(trusted_key, &target, &suffix, &head)?;
    Ok((suffix, inclusion))
}

fn checked_attestation(
    stored: &StoredVerification,
    attestation_sha256: &str,
) -> Result<Attestation, EvidenceError> {
    let raw = stored.attestation.as_ref().ok_or(EvidenceError::Bound)?;
    let attestation: Attestation =
        serde_json::from_value(raw.clone()).map_err(|_| EvidenceError::Attestation)?;
    let subject_kind = match &attestation.subject {
        Subject::Pair(_) => "pair",
        Subject::Project(_) | Subject::Source(_) => "project",
        Subject::Export(_) => "export",
    };
    // The typed deserializer allows unknown JSON fields. Do not silently discard a field of
    // the stored evidence, even if its typed seal still checks.
    if serde_json::to_value(&attestation).ok().as_ref() != Some(raw)
        || attestation.schema != SCHEMA
        || attestation.attestation_sha256 != attestation_sha256
        || !attestation.check_seal()
        || attestation.run.runner != "qed"
        || attestation.run.operated_by != "qed"
        || attestation.run.run_id != stored.run_id.to_string()
        || subject_kind != stored.kind
        || attestation.claim.result != RunResult::Pass
        || RunResult::of_steps(&attestation.steps) != RunResult::Pass
        || stored.environment_id.as_deref() != Some(&attestation.environment.id)
        || stored.subject_sha256.is_none()
        || attestation.subject.digest().ok() != stored.subject_sha256
    {
        return Err(EvidenceError::Attestation);
    }
    Ok(attestation)
}

fn covering_head(stored: &StoredVerification) -> Result<SignedHead, EvidenceError> {
    let seq = stored.head_seq.ok_or(EvidenceError::Unsigned)?;
    Ok(SignedHead {
        seq: u64::try_from(seq).map_err(|_| InclusionError::Sequence)?,
        head: stored.head.clone().ok_or(InclusionError::Identity)?,
        key_id: stored.key_id.clone().ok_or(InclusionError::Signature)?,
        signature: stored.signature.clone().ok_or(InclusionError::Signature)?,
    })
}

#[derive(Deserialize)]
struct BoundedEntry {
    seq: i64,
    prev: Option<String>,
    attestation_sha256: Option<String>,
    entry_sha256: Option<String>,
}

fn checked_suffix(value: Value) -> Result<Vec<Entry>, EvidenceError> {
    // SQL has already limited the count and the width of each field before collecting rows.
    // The only neighboring information is the public log's digest fields.
    let size = value.as_array().ok_or(InclusionError::Identity)?.len();
    if size > MAX_INCLUSION_SUFFIX {
        return Err(EvidenceError::Bound);
    }
    let rows: Vec<BoundedEntry> =
        serde_json::from_value(value).map_err(|_| InclusionError::Identity)?;
    rows.into_iter()
        .map(|row| {
            Ok(Entry {
                seq: u64::try_from(row.seq).map_err(|_| InclusionError::Sequence)?,
                prev: row.prev.ok_or(InclusionError::Identity)?,
                attestation_sha256: row.attestation_sha256.ok_or(InclusionError::Identity)?,
                entry_sha256: row.entry_sha256.ok_or(InclusionError::Identity)?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
