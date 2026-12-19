//! Exact public source and stock Lake lookup within the signed delivery index.

use anyhow::{Context as _, ensure};
use sqlx::FromRow;
use uuid::Uuid;

use super::{PublicArtifact, PublicPackageAdmission, PublicPackageIndex, hex64};
use crate::{
    module::is_sha256,
    package::artifacts::allocated::AllocationVersion,
    project::{ProjectClaim, RepoId},
};

const MAX_DISCOVERY: i64 = 64;

/// Each row is an independently admitted signed verification of an exact output and
/// transport. More than one row requires an explicit choice, even when two runs
/// independently admitted the same output. No automatic preference is defined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicPackageDiscovery {
    pub admissions: Vec<PublicPackageAdmission>,
    pub has_more: bool,
}
impl PublicPackageDiscovery {
    pub fn is_ambiguous(&self) -> bool {
        self.has_more || self.admissions.len() > 1
    }
}

/// Internal exact archive selection, including the map input identity. The caller still
/// has to verify the selected immutable version bytes. The Lake hash is an index only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicArchiveSelection {
    pub input_hash: String,
    pub lake_hash: String,
    pub artifact: AllocationVersion,
}

#[derive(FromRow)]
pub(super) struct DiscoveryRow {
    build_key: String,
    build_profile_sha256: String,
    manifest_sha256: String,
    transport_sha256: String,
    verification_id: Uuid,
    run_id: Uuid,
    finished_at: String,
    attestation_sha256: String,
    coverage_sha256: String,
    log_entry_seq: i64,
    log_entry_sha256: String,
    signed_head_seq: i64,
    signed_head_sha256: String,
    signing_key_sha256: String,
}
impl DiscoveryRow {
    pub(super) fn admission(self) -> anyhow::Result<PublicPackageAdmission> {
        ensure!(
            self.log_entry_seq > 0
                && self.signed_head_seq >= self.log_entry_seq
                && is_sha256(&self.build_profile_sha256),
            "public package signed coordinates or build profile differ"
        );
        Ok(PublicPackageAdmission {
            build_key: self.build_key,
            build_profile_sha256: self.build_profile_sha256,
            manifest_sha256: self.manifest_sha256,
            transport_sha256: self.transport_sha256,
            verification_id: self.verification_id,
            run_id: self.run_id,
            finished_at: self.finished_at,
            attestation_sha256: self.attestation_sha256,
            coverage_sha256: self.coverage_sha256,
            log_entry_seq: self.log_entry_seq as u64,
            log_entry_sha256: self.log_entry_sha256,
            signed_head_seq: self.signed_head_seq as u64,
            signed_head_sha256: self.signed_head_sha256,
            signing_key_sha256: self.signing_key_sha256,
        })
    }
}

pub(super) fn source_project_key(
    repository_key: &str,
    commit: &str,
    subdirectory: &str,
    toolchain_manifest_sha256: &str,
    limit: i64,
) -> anyhow::Result<String> {
    ensure!(
        (1..=MAX_DISCOVERY).contains(&limit)
            && repository_key.len() <= 512
            && subdirectory.len() <= crate::project::MAX_PROJECT_PATH
            && commit.len() == 40
            && commit
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && is_sha256(toolchain_manifest_sha256),
        "invalid exact public package discovery identity or bound"
    );
    let url = format!("https://{repository_key}");
    ensure!(
        RepoId::parse(&url).is_ok_and(|r| r.key() == repository_key),
        "expected a canonical HTTPS repository key"
    );
    let claim =
        ProjectClaim::repository_at(&url, (!subdirectory.is_empty()).then_some(subdirectory))?;
    Ok(claim
        .key()
        .context("canonical project key missing")?
        .to_owned())
}
pub(super) fn discovery(
    mut rows: Vec<DiscoveryRow>,
    limit: i64,
) -> anyhow::Result<PublicPackageDiscovery> {
    rows.sort_by(|a, b| {
        (&a.manifest_sha256, &a.transport_sha256, a.verification_id).cmp(&(
            &b.manifest_sha256,
            &b.transport_sha256,
            b.verification_id,
        ))
    });
    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    Ok(PublicPackageDiscovery {
        admissions: rows
            .into_iter()
            .map(DiscoveryRow::admission)
            .collect::<anyhow::Result<_>>()?,
        has_more,
    })
}
impl PublicPackageIndex {
    /// Find bounded ordered signed admissions by the complete source identity. The repository
    /// is the canonical HTTPS key without a scheme, the commit is an exact lower-case Git
    /// SHA-1, and the toolchain manifest digest binds the exact release and platform. An empty
    /// subdirectory selects only the repository root. This lookup never fetches source or
    /// selects a latest/preferred result.
    pub async fn discover_source(
        &self,
        repository_key: &str,
        commit: &str,
        subdirectory: &str,
        toolchain_manifest_sha256: &str,
        limit: i64,
    ) -> anyhow::Result<PublicPackageDiscovery> {
        let project_key = source_project_key(
            repository_key,
            commit,
            subdirectory,
            toolchain_manifest_sha256,
            limit,
        )?;
        let rows:Vec<DiscoveryRow>=sqlx::query_as("select p.build_key,p.build_profile_sha256,a.manifest_sha256,a.transport_sha256,a.verification_id,a.run_id,v.attestation->'run'->>'finished_at' as finished_at,a.attestation_sha256,a.coverage_sha256,a.log_entry_seq,a.log_entry_sha256,a.signed_head_seq,a.signed_head_sha256,a.signing_key_sha256 from registry_package_versions p join registry_package_current_admissions a using(scope_id,manifest_sha256) join verifications v on v.id=a.verification_id join registry_artifact_selections s on s.scope_id=p.scope_id and s.sha256=p.manifest_sha256 and s.bytes=p.manifest_bytes where p.scope_id=$1 and p.project_key=$2 and p.commit=$3 and p.toolchain_manifest_sha256=$4 and a.source_policy_sha256=$5 and a.source_review_sha256=any($6) and s.store_id=$7 and registry_package_lineage_allowed(a.verification_id,false,a.dependency_count,$5,$6,$7,a.signing_key_sha256) order by a.manifest_sha256,a.transport_sha256,a.verification_id limit $8").bind(Uuid::nil()).bind(project_key).bind(commit).bind(toolchain_manifest_sha256).bind(self.policy.semantics_sha256()).bind(self.policy.reviewed_evidence_sha256()).bind(self.store.digest()).bind(limit+1).fetch_all(&self.pool).await?;
        discovery(rows, limit)
    }

    /// Resolve a stock Lake archive key within one exact package and transport. The unique
    /// mapping supplies its input hash, then the exact typed delivery lookup rechecks the
    /// current signed admission, source policy and store. There is no global hash lookup.
    pub async fn find_archive(
        &self,
        manifest: &str,
        transport: &str,
        lake_hash: &str,
    ) -> anyhow::Result<Option<PublicArchiveSelection>> {
        if !is_sha256(manifest) || !is_sha256(transport) || !hex64(lake_hash) {
            return Ok(None);
        }
        let input_hash:Option<String>=sqlx::query_scalar("select a.input_hash from registry_package_archives a where a.scope_id=$1 and a.manifest_sha256=$2 and a.transport_sha256=$3 and a.lake_hash=$4 and exists(select 1 from registry_package_current_admissions p where p.scope_id=a.scope_id and p.manifest_sha256=a.manifest_sha256 and p.transport_sha256=a.transport_sha256 and p.source_policy_sha256=$5 and p.source_review_sha256=any($6) and registry_package_lineage_allowed(p.verification_id,false,p.dependency_count,$5,$6,$7,p.signing_key_sha256))").bind(Uuid::nil()).bind(manifest).bind(transport).bind(lake_hash).bind(self.policy.semantics_sha256()).bind(self.policy.reviewed_evidence_sha256()).bind(self.store.digest()).fetch_optional(&self.pool).await?;
        let Some(input_hash) = input_hash else {
            return Ok(None);
        };
        let artifact = self
            .resolve(
                manifest,
                transport,
                PublicArtifact::Archive {
                    input_hash: &input_hash,
                    lake_hash,
                },
            )
            .await?;
        Ok(artifact.map(|artifact| PublicArchiveSelection {
            input_hash,
            lake_hash: lake_hash.into(),
            artifact,
        }))
    }
}
