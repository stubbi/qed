//! Public read-only database adapter. The worker's reconciled policy and the reader's
//! independently configured pins must both permit a lookup. The web role can execute only
//! fixed public selectors, never query artifact ledgers, pending captures or raw links.

use anyhow::ensure;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    CurrentSourcePolicy, PublicArchiveSelection, PublicArtifact, PublicPackageDiscovery,
    artifact_args, hex64,
    lookup::{DiscoveryRow, discovery, source_project_key},
};
use crate::{
    module::is_sha256,
    package::{
        RegistryPolicy, Scope,
        artifacts::{
            ArtifactDigest, StoreId, Version,
            allocated::{AllocationKey, AllocationVersion},
        },
    },
};

struct ReadPins {
    store: StoreId,
    policy: CurrentSourcePolicy,
    signing_key_sha256: String,
}
impl ReadPins {
    fn new(policy: &RegistryPolicy) -> anyhow::Result<Self> {
        Ok(Self {
            store: StoreId::new(policy.store_sha256.clone())?,
            policy: CurrentSourcePolicy::new(
                policy.policy_sha256.clone(),
                policy.review_digests.clone(),
            )?,
            signing_key_sha256: crate::sha256_hex(policy.log_key.as_bytes()),
        })
    }
}

/// Reconcile the trusted worker configuration atomically, without updating a package admission,
/// attestation, verdict or pending capture. No configured policy means deny all. Run this from
/// the authoritative worker configuration during startup, including when delivery is disabled.
pub async fn reconcile_public_package_policy(
    pool: &PgPool,
    policy: Option<&RegistryPolicy>,
) -> anyhow::Result<()> {
    let pins = policy.map(ReadPins::new).transpose()?;
    let enabled = pins.is_some();
    let review_digests = pins
        .as_ref()
        .map(|p| p.policy.reviewed_evidence_sha256())
        .unwrap_or_default();
    sqlx::query("insert into registry_package_active_policy(singleton,enabled,source_policy_sha256,source_review_sha256,store_id,signing_key_sha256) values(true,$1,$2,$3,$4,$5) on conflict(singleton) do update set enabled=excluded.enabled,source_policy_sha256=excluded.source_policy_sha256,source_review_sha256=excluded.source_review_sha256,store_id=excluded.store_id,signing_key_sha256=excluded.signing_key_sha256")
        .bind(enabled)
        .bind(pins.as_ref().map(|p| p.policy.semantics_sha256()))
        .bind(review_digests)
        .bind(pins.as_ref().map(|p| p.store.digest()))
        .bind(pins.as_ref().map(|p| p.signing_key_sha256.as_str()))
        .execute(pool).await?;
    Ok(())
}

/// Use only with a public-scope exact-version read credential. This adapter returns internal
/// allocation versions, never provider keys supplied by clients or a public storage URL.
pub struct PublicPackageReader {
    pool: PgPool,
    pins: ReadPins,
}
impl PublicPackageReader {
    pub fn new(pool: PgPool, policy: &RegistryPolicy) -> anyhow::Result<Self> {
        Ok(Self {
            pool,
            pins: ReadPins::new(policy)?,
        })
    }
    pub fn store_id(&self) -> &StoreId {
        &self.pins.store
    }

    pub async fn contains_exact(
        &self,
        build: &str,
        manifest: &str,
        transport: &str,
    ) -> anyhow::Result<bool> {
        if ![build, manifest, transport].into_iter().all(is_sha256) {
            return Ok(false);
        }
        Ok(
            sqlx::query_scalar("select registry_package_read_contains($1,$2,$3,$4,$5,$6,$7)")
                .bind(build)
                .bind(manifest)
                .bind(transport)
                .bind(self.pins.policy.semantics_sha256())
                .bind(self.pins.policy.reviewed_evidence_sha256())
                .bind(self.pins.store.digest())
                .bind(&self.pins.signing_key_sha256)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// Resolve an exact public logical object. Verify the selected immutable object's bytes
    /// independently before returning content to a client.
    pub async fn resolve(
        &self,
        manifest: &str,
        transport: &str,
        artifact: PublicArtifact<'_>,
    ) -> anyhow::Result<Option<AllocationVersion>> {
        if !is_sha256(manifest) || !is_sha256(transport) {
            return Ok(None);
        }
        let Some((kind, arg1, arg2, arg3, arg4)) = artifact_args(artifact) else {
            return Ok(None);
        };
        let row:Option<(Uuid,String,String,i64,String)>=sqlx::query_as("select generation,store_id,sha256,bytes,version_id from registry_package_read_artifact($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
            .bind(manifest).bind(transport).bind(kind).bind(arg1).bind(arg2).bind(arg3).bind(arg4)
            .bind(self.pins.policy.semantics_sha256()).bind(self.pins.policy.reviewed_evidence_sha256())
            .bind(self.pins.store.digest()).bind(&self.pins.signing_key_sha256)
            .fetch_optional(&self.pool).await?;
        row.map(
            |(generation, store, sha, bytes, version)| -> anyhow::Result<_> {
                ensure!(
                    store == self.pins.store.digest() && bytes >= 0,
                    "public selected store or size differs"
                );
                Ok(Version::new(
                    self.pins.store.clone(),
                    AllocationKey::new(
                        Scope::Public,
                        generation,
                        ArtifactDigest::new(sha, bytes as u64)?,
                    )?,
                    version,
                )?)
            },
        )
        .transpose()
    }

    pub async fn discover_source(
        &self,
        repository: &str,
        commit: &str,
        subdirectory: &str,
        toolchain_manifest_sha256: &str,
        limit: i64,
    ) -> anyhow::Result<PublicPackageDiscovery> {
        self.discover_source_with_profile(
            repository,
            commit,
            subdirectory,
            toolchain_manifest_sha256,
            None,
            limit,
        )
        .await
    }

    /// Filter by an exact build profile before applying the result bound. No
    /// preference, compatibility inference or newest-build selection is made.
    pub async fn discover_source_with_profile(
        &self,
        repository: &str,
        commit: &str,
        subdirectory: &str,
        toolchain_manifest_sha256: &str,
        build_profile_sha256: Option<&str>,
        limit: i64,
    ) -> anyhow::Result<PublicPackageDiscovery> {
        anyhow::ensure!(
            build_profile_sha256.is_none_or(is_sha256),
            "invalid exact build profile digest"
        );
        let project_key = source_project_key(
            repository,
            commit,
            subdirectory,
            toolchain_manifest_sha256,
            limit,
        )?;
        let rows: Vec<DiscoveryRow> = sqlx::query_as(
            "select * from registry_package_read_source_profile($1,$2,$3,$4,$5,$6,$7,$8,$9)",
        )
        .bind(project_key)
        .bind(commit)
        .bind(toolchain_manifest_sha256)
        .bind(build_profile_sha256)
        .bind(self.pins.policy.semantics_sha256())
        .bind(self.pins.policy.reviewed_evidence_sha256())
        .bind(self.pins.store.digest())
        .bind(&self.pins.signing_key_sha256)
        .bind(limit + 1)
        .fetch_all(&self.pool)
        .await?;
        let result = discovery(rows, limit)?;
        anyhow::ensure!(
            build_profile_sha256.is_none_or(|profile| result
                .admissions
                .iter()
                .all(|a| a.build_profile_sha256 == profile)),
            "public source result differs from the requested build profile"
        );
        Ok(result)
    }

    /// Stock Lake hash confined to the exact transport; the independently measured SHA-256
    /// selection and exact input hash remain necessary. The second lookup rechecks eligibility.
    pub async fn find_archive(
        &self,
        manifest: &str,
        transport: &str,
        lake_hash: &str,
    ) -> anyhow::Result<Option<PublicArchiveSelection>> {
        if !is_sha256(manifest) || !is_sha256(transport) || !hex64(lake_hash) {
            return Ok(None);
        }
        let input_hash: Option<String> = sqlx::query_scalar(
            "select input_hash from registry_package_read_archive_input($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(manifest)
        .bind(transport)
        .bind(lake_hash)
        .bind(self.pins.policy.semantics_sha256())
        .bind(self.pins.policy.reviewed_evidence_sha256())
        .bind(self.pins.store.digest())
        .bind(&self.pins.signing_key_sha256)
        .fetch_optional(&self.pool)
        .await?;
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
