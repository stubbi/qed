//! Public package admission and exact delivery metadata. The trusted coordinator supplies
//! independently signed public project evidence and reviewed redistribution entitlement.
//! This append-only index cannot create a verification, confer a verdict, issue a public
//! URL, or infer admission from an artifact's presence. The live worker/web remain held.

use std::collections::BTreeMap;

use crate::{
    attestation::Attestation,
    db::dependency_evidence::PublicProjectLogEvidence,
    module::is_sha256,
    package::{
        LakeTransport, PackageVersion, RegistryBuildProfile, RegistryDependencyEvidence, Scope,
        SourceTree, ToolchainManifest,
        artifacts::{
            ArtifactDigest, StoreId, Version,
            allocated::{AllocationKey, AllocationVersion},
        },
    },
};
use anyhow::ensure;
use sqlx::{PgPool, Postgres, QueryBuilder, Transaction};
use uuid::Uuid;

mod identity;
mod lookup;
mod pending;
mod reader;
use identity::{AdmissionRow, ArchiveLink, CoverageLink, Link, TransportRow, VersionRow, validate};
pub use lookup::{PublicArchiveSelection, PublicPackageDiscovery};
pub use pending::{
    PendingCapture, PendingCaptureKey, PendingCaptureState, PendingObject, PendingObjectSelection,
    PendingPackageIndex,
};
pub use reader::{PublicPackageReader, reconcile_public_package_policy};

/// Deliberately narrow, explicitly reviewed redistribution policies. A licence name alone is
/// not evidence of rights. The trusted coordinator establishes the current source policy for
/// the exact source, all independently admitted dependencies, and redistribution of its own outputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedistributionLicense {
    Mit,
    Apache20,
    Bsd2Clause,
    Bsd3Clause,
}
impl RedistributionLicense {
    pub fn spdx_id(self) -> &'static str {
        match self {
            Self::Mit => "MIT",
            Self::Apache20 => "Apache-2.0",
            Self::Bsd2Clause => "BSD-2-Clause",
            Self::Bsd3Clause => "BSD-3-Clause",
        }
    }
}

/// An independent, current reviewed source-policy decision. No public request deserializes this
/// type. The policy and review digests name the coordinator's reviewed evidence; returning them
/// does not independently establish legal entitlement. Keep the evidence in its trusted store.
#[derive(Debug, Clone, Copy)]
pub struct PublicSourceEntitlement<'a> {
    pub repository: &'a str,
    pub commit: &'a str,
    pub subdirectory: &'a str,
    pub source_tree_sha256: &'a str,
    pub license: RedistributionLicense,
    pub policy_sha256: &'a str,
    pub review_evidence_sha256: &'a str,
}

/// Independently authenticated child evidence and immutable descriptor bytes. Only the
/// bounded trusted worker admission adapter obtains PublicProjectLogEvidence; a caller
/// cannot substitute a boolean or an upstream build claim for it.
pub struct RegistryAdmissionDependency {
    pub evidence: RegistryDependencyEvidence,
    pub proof: PublicProjectLogEvidence,
    pub version: PackageVersion,
    pub raw_lock: Vec<u8>,
}
#[derive(Clone, Copy)]
pub struct DependentAdmissionInput<'a> {
    pub raw_lock: &'a [u8],
    pub children: &'a [RegistryAdmissionDependency],
}

pub struct AdmissionInput<'a> {
    pub evidence: &'a PublicProjectLogEvidence,
    pub version: &'a PackageVersion,
    pub source_tree: &'a SourceTree,
    pub toolchain_manifest: &'a ToolchainManifest,
    pub build_profile: &'a RegistryBuildProfile,
    pub transport: &'a LakeTransport,
    pub raw_mapping: &'a [u8],
    pub coverage: &'a [u8],
    pub module_views: &'a BTreeMap<String, Vec<u8>>,
    pub dependent: Option<DependentAdmissionInput<'a>>,
    pub entitlement: PublicSourceEntitlement<'a>,
}

/// Current reviewed source policy. The semantics digest names the reviewed policy version;
/// membership names independent exact source decisions. Changing unrelated rules leaves an
/// existing decision usable, while removing its review digest refuses future delivery.
#[derive(Debug, Clone)]
pub struct CurrentSourcePolicy {
    semantics_sha256: String,
    reviewed_evidence_sha256: Vec<String>,
}
impl CurrentSourcePolicy {
    pub fn new(
        semantics_sha256: String,
        mut reviewed_evidence_sha256: Vec<String>,
    ) -> anyhow::Result<Self> {
        ensure!(
            is_sha256(&semantics_sha256)
                && reviewed_evidence_sha256.len() <= 4096
                && reviewed_evidence_sha256.iter().all(|d| is_sha256(d)),
            "invalid reviewed source policy identity or bound"
        );
        reviewed_evidence_sha256.sort();
        ensure!(
            reviewed_evidence_sha256.windows(2).all(|w| w[0] < w[1]),
            "repeated reviewed source evidence digest"
        );
        Ok(Self {
            semantics_sha256,
            reviewed_evidence_sha256,
        })
    }
    pub fn semantics_sha256(&self) -> &str {
        &self.semantics_sha256
    }
    pub fn reviewed_evidence_sha256(&self) -> &[String] {
        &self.reviewed_evidence_sha256
    }
    pub fn allows(&self, policy: &str, review: &str) -> bool {
        policy == self.semantics_sha256
            && self
                .reviewed_evidence_sha256
                .binary_search_by(|d| d.as_str().cmp(review))
                .is_ok()
    }
}

/// Capture data from the exact already recorded ordinary project run. This is not signed
/// admission evidence. Pending records are internal and cannot authorize public delivery.
pub struct PendingCaptureInput<'a> {
    pub verification_id: Uuid,
    pub attestation: &'a Attestation,
    pub version: &'a PackageVersion,
    pub source_tree: &'a SourceTree,
    pub toolchain_manifest: &'a ToolchainManifest,
    pub build_profile: &'a RegistryBuildProfile,
    pub transport: &'a LakeTransport,
    pub raw_mapping: &'a [u8],
    pub coverage: &'a [u8],
    pub module_views: &'a BTreeMap<String, Vec<u8>>,
    pub dependent: Option<DependentAdmissionInput<'a>>,
    pub entitlement: PublicSourceEntitlement<'a>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicPackageAdmission {
    pub build_key: String,
    /// Exact qualified build profile; a different digest is not interchangeable.
    pub build_profile_sha256: String,
    pub manifest_sha256: String,
    pub transport_sha256: String,
    pub verification_id: Uuid,
    pub run_id: Uuid,
    /// Exact sealed run completion time. The admitted verification had result Pass.
    pub finished_at: String,
    pub attestation_sha256: String,
    pub coverage_sha256: String,
    pub log_entry_seq: u64,
    pub log_entry_sha256: String,
    pub signed_head_seq: u64,
    pub signed_head_sha256: String,
    pub signing_key_sha256: String,
}

/// File or evidence selector within the independently selected exact package and transport.
/// Lake hashes are only indexes. Both map hashes and the transport/package digest are required.
#[derive(Debug, Clone, Copy)]
pub enum PublicArtifact<'a> {
    Manifest,
    SourceTree,
    ToolchainManifest,
    BuildProfile,
    File(&'a str),
    ModuleView(&'a str),
    Transport,
    Mapping,
    Archive {
        input_hash: &'a str,
        lake_hash: &'a str,
    },
    Coverage {
        verification_id: Uuid,
        attestation_sha256: &'a str,
    },
    SyntheticRoot {
        verification_id: Uuid,
        attestation_sha256: &'a str,
    },
    CoverageView {
        verification_id: Uuid,
        attestation_sha256: &'a str,
        observer: PackageObserver,
        target: &'a str,
    },
}

/// The two exact pinned observation modes retained in the sealed coverage report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageObserver {
    Lean,
    Lean4Lean,
}
impl PackageObserver {
    fn as_str(self) -> &'static str {
        match self {
            Self::Lean => "lean",
            Self::Lean4Lean => "lean4_lean",
        }
    }
}

/// Trusted worker adapter to the public scope only. The exact store identity comes from
/// configuration, never a request or a database row. No web role has raw table access yet.
pub struct PublicPackageIndex {
    pool: PgPool,
    store: StoreId,
    policy: CurrentSourcePolicy,
}
impl PublicPackageIndex {
    pub fn new(pool: PgPool, store: StoreId, policy: CurrentSourcePolicy) -> anyhow::Result<Self> {
        Ok(Self {
            pool,
            store,
            policy,
        })
    }
    pub async fn admit(&self, input: AdmissionInput<'_>) -> anyhow::Result<PublicPackageAdmission> {
        let v = validate(input)?;
        ensure!(
            self.policy.allows(
                &v.admission.source_policy_sha256,
                &v.admission.source_review_sha256
            ),
            "reviewed source entitlement policy is not current"
        );
        let scope = Uuid::nil();
        let manifest = &v.record.manifest_sha256;
        let transport = &v.record.transport_sha256;
        let mut tx = self.pool.begin().await?;
        sqlx::query("select pg_advisory_xact_lock(hashtextextended('registry-package:' || $1, 0))")
            .bind(manifest)
            .execute(&mut *tx)
            .await?;
        let current:bool=sqlx::query_scalar("select exists(select 1 from registry_package_public_runs where verification_id=$1 and run_id=$2 and attestation_sha256=$3 and project_key=$4 and commit=$5 and toolchain=$6 and source_lock_sha256=$7)")
            .bind(v.record.verification_id).bind(v.record.run_id).bind(&v.record.attestation_sha256).bind(&v.version.project_key).bind(&v.version.commit).bind(&v.version.toolchain).bind(&v.version.source_lock_sha256).fetch_one(&mut *tx).await?;
        ensure!(current, "public package proof is no longer eligible");
        let wanted: Vec<&str> = v.selection.keys().map(String::as_str).collect();
        let selected:Vec<(String,i64,String)>=sqlx::query_as("select sha256,bytes,store_id from registry_artifact_selections where scope_id=$1 and sha256=any($2)").bind(scope).bind(wanted).fetch_all(&mut *tx).await?;
        ensure!(
            selected.len() == v.selection.len()
                && selected
                    .iter()
                    .all(|(sha, bytes, store)| v.selection.get(sha) == Some(bytes)
                        && store == self.store.digest()),
            "required public exact artifact selection missing or differs"
        );
        let old:Option<VersionRow>=sqlx::query_as("select manifest_bytes,build_key,source_tree_sha256,source_tree_bytes,toolchain_manifest_sha256,toolchain_manifest_bytes,build_profile_sha256,build_profile_bytes,project_key,commit,toolchain,source_lock_sha256,file_count,view_count from registry_package_versions where scope_id=$1 and manifest_sha256=$2").bind(scope).bind(manifest).fetch_optional(&mut *tx).await?;
        if let Some(old) = old {
            ensure!(old == v.version, "immutable package version differs");
        } else {
            let r = &v.version;
            sqlx::query("insert into registry_package_versions(scope_id,manifest_sha256,manifest_bytes,build_key,source_tree_sha256,source_tree_bytes,toolchain_manifest_sha256,toolchain_manifest_bytes,build_profile_sha256,build_profile_bytes,project_key,commit,toolchain,source_lock_sha256,file_count,view_count) values($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)")
                .bind(scope).bind(manifest).bind(r.manifest_bytes).bind(&r.build_key).bind(&r.source_tree_sha256).bind(r.source_tree_bytes).bind(&r.toolchain_manifest_sha256).bind(r.toolchain_manifest_bytes).bind(&r.build_profile_sha256).bind(r.build_profile_bytes).bind(&r.project_key).bind(&r.commit).bind(&r.toolchain).bind(&r.source_lock_sha256).bind(r.file_count).bind(r.view_count).execute(&mut *tx).await?;
            insert_links(&mut tx, scope, manifest, &v.files, false).await?;
            insert_links(&mut tx, scope, manifest, &v.views, true).await?;
        }
        let mut existing_files:Vec<Link>=sqlx::query_as("select path as name,sha256,bytes from registry_package_files where scope_id=$1 and manifest_sha256=$2").bind(scope).bind(manifest).fetch_all(&mut *tx).await?;
        let mut existing_views:Vec<Link>=sqlx::query_as("select module as name,sha256,bytes from registry_package_module_views where scope_id=$1 and manifest_sha256=$2").bind(scope).bind(manifest).fetch_all(&mut *tx).await?;
        existing_files.sort_by(|a, b| a.name.cmp(&b.name));
        existing_views.sort_by(|a, b| a.name.cmp(&b.name));
        ensure!(
            existing_files == v.files && existing_views == v.views,
            "immutable package file or module view index differs"
        );
        let old:Option<TransportRow>=sqlx::query_as("select transport_bytes,mapping_sha256,mapping_bytes,archive_count from registry_package_transports where scope_id=$1 and manifest_sha256=$2 and transport_sha256=$3").bind(scope).bind(manifest).bind(transport).fetch_optional(&mut *tx).await?;
        if let Some(old) = old {
            ensure!(old == v.transport, "immutable package transport differs");
        } else {
            let r = &v.transport;
            sqlx::query("insert into registry_package_transports(scope_id,manifest_sha256,transport_sha256,transport_bytes,mapping_sha256,mapping_bytes,archive_count) values($1,$2,$3,$4,$5,$6,$7)").bind(scope).bind(manifest).bind(transport).bind(r.transport_bytes).bind(&r.mapping_sha256).bind(r.mapping_bytes).bind(r.archive_count).execute(&mut *tx).await?;
            let mut q = QueryBuilder::<Postgres>::new(
                "insert into registry_package_archives(scope_id,manifest_sha256,transport_sha256,input_hash,lake_hash,sha256,bytes) ",
            );
            q.push_values(&v.archives, |mut row, a| {
                row.push_bind(scope)
                    .push_bind(manifest)
                    .push_bind(transport)
                    .push_bind(&a.input_hash)
                    .push_bind(&a.lake_hash)
                    .push_bind(&a.sha256)
                    .push_bind(a.bytes);
            });
            q.build().execute(&mut *tx).await?;
        }
        let mut old:Vec<ArchiveLink>=sqlx::query_as("select input_hash,lake_hash,sha256,bytes from registry_package_archives where scope_id=$1 and manifest_sha256=$2 and transport_sha256=$3").bind(scope).bind(manifest).bind(transport).fetch_all(&mut *tx).await?;
        let mut expected = v.archives;
        old.sort_by(|a, b| a.input_hash.cmp(&b.input_hash));
        expected.sort_by(|a, b| a.input_hash.cmp(&b.input_hash));
        ensure!(
            old == expected,
            "immutable package transport archive index differs"
        );
        let old:Option<AdmissionRow>=sqlx::query_as("select manifest_sha256,transport_sha256,run_id,attestation_sha256,log_entry_seq,log_entry_sha256,signed_head_seq,signed_head_sha256,signing_key_sha256,head_key_id,head_signature,coverage_sha256,coverage_bytes,root_olean_sha256,root_olean_bytes,closure_sha256,spdx_id,source_policy_sha256,source_review_sha256,dependency_count from registry_package_admissions where verification_id=$1").bind(v.record.verification_id).fetch_optional(&mut *tx).await?;
        if let Some(old) = old {
            ensure!(old == v.admission, "immutable package admission differs");
        } else {
            let mut q = QueryBuilder::<Postgres>::new(
                "insert into registry_package_coverage_views(scope_id,manifest_sha256,transport_sha256,verification_id,observer,target,sha256,bytes) ",
            );
            q.push_values(&v.coverage_views, |mut row, link| {
                row.push_bind(scope)
                    .push_bind(manifest)
                    .push_bind(transport)
                    .push_bind(v.record.verification_id)
                    .push_bind(&link.observer)
                    .push_bind(&link.target)
                    .push_bind(&link.sha256)
                    .push_bind(link.bytes);
            });
            q.build().execute(&mut *tx).await?;
            for (ordinal, child) in v.dependencies.iter().enumerate() {
                sqlx::query("insert into registry_package_admission_dependencies(scope_id,manifest_sha256,transport_sha256,verification_id,ordinal,child_manifest_sha256,child_transport_sha256,child_verification_id,evidence) values($1,$2,$3,$4,$5,$6,$7,$8,$9)")
                    .bind(scope).bind(manifest).bind(transport).bind(v.record.verification_id).bind(ordinal as i32).bind(&child.manifest_sha256).bind(&child.transport_sha256).bind(child.verification_id).bind(serde_json::to_value(child)?).execute(&mut *tx).await?;
            }
            let r = &v.admission;
            sqlx::query("insert into registry_package_admissions(scope_id,manifest_sha256,transport_sha256,verification_id,run_id,attestation_sha256,log_entry_seq,log_entry_sha256,signed_head_seq,signed_head_sha256,signing_key_sha256,head_key_id,head_signature,coverage_sha256,coverage_bytes,root_olean_sha256,root_olean_bytes,closure_sha256,spdx_id,source_policy_sha256,source_review_sha256,dependency_count) values($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22)").bind(scope).bind(manifest).bind(transport).bind(v.record.verification_id).bind(r.run_id).bind(&r.attestation_sha256).bind(r.log_entry_seq).bind(&r.log_entry_sha256).bind(r.signed_head_seq).bind(&r.signed_head_sha256).bind(&r.signing_key_sha256).bind(&r.head_key_id).bind(&r.head_signature).bind(&r.coverage_sha256).bind(r.coverage_bytes).bind(&r.root_olean_sha256).bind(r.root_olean_bytes).bind(&r.closure_sha256).bind(&r.spdx_id).bind(&r.source_policy_sha256).bind(&r.source_review_sha256).bind(r.dependency_count).execute(&mut *tx).await?;
        }
        let mut stored_views:Vec<CoverageLink>=sqlx::query_as("select observer,target,sha256,bytes from registry_package_coverage_views where scope_id=$1 and manifest_sha256=$2 and transport_sha256=$3 and verification_id=$4").bind(scope).bind(manifest).bind(transport).bind(v.record.verification_id).fetch_all(&mut *tx).await?;
        stored_views.sort_by(|a, b| (&a.observer, &a.target).cmp(&(&b.observer, &b.target)));
        ensure!(
            stored_views == v.coverage_views,
            "immutable package coverage view index differs"
        );
        ensure!(
            read_dependency_lineage(
                &mut tx,
                v.record.verification_id,
                false,
                v.admission.dependency_count
            )
            .await?
                == v.dependencies,
            "immutable admitted dependency roster differs"
        );
        let current:bool=sqlx::query_scalar("select exists(select 1 from registry_package_current_admissions a where a.scope_id=$1 and a.verification_id=$2 and registry_package_lineage_allowed(a.verification_id,false,a.dependency_count,$3,$4,$5,a.signing_key_sha256))")
            .bind(scope).bind(v.record.verification_id).bind(self.policy.semantics_sha256()).bind(self.policy.reviewed_evidence_sha256()).bind(self.store.digest()).fetch_one(&mut *tx).await?;
        ensure!(
            current,
            "package or exact child admission no longer current"
        );
        tx.commit().await?;
        Ok(v.record)
    }

    /// Resolve an exact public build/output/transport identity. No preferred result or listing is
    /// inferred. Current public eligibility is checked at this statement's snapshot.
    pub async fn contains_exact(
        &self,
        build_key: &str,
        manifest: &str,
        transport: &str,
    ) -> anyhow::Result<bool> {
        if ![build_key, manifest, transport].into_iter().all(is_sha256) {
            return Ok(false);
        }
        Ok(sqlx::query_scalar("select exists(select 1 from registry_package_current_admissions a join registry_package_versions p using(scope_id,manifest_sha256) where a.scope_id=$1 and p.build_key=$2 and a.manifest_sha256=$3 and a.transport_sha256=$4 and a.source_policy_sha256=$5 and a.source_review_sha256=any($6) and registry_package_lineage_allowed(a.verification_id,false,a.dependency_count,$5,$6,$7,a.signing_key_sha256) and exists(select 1 from registry_artifact_selections s where s.scope_id=a.scope_id and s.sha256=a.manifest_sha256 and s.store_id=$7))").bind(Uuid::nil()).bind(build_key).bind(manifest).bind(transport).bind(self.policy.semantics_sha256()).bind(self.policy.reviewed_evidence_sha256()).bind(self.store.digest()).fetch_one(&self.pool).await?)
    }

    /// Resolve the already authorized exact immutable selection for one logical artifact. The
    /// caller must read back this exact version with the allocation port and check its bytes.
    /// The returned capability is internal and must not be used as a public/provider URL.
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
        let row: Option<(Uuid, String, String, i64, String)> = sqlx::query_as(RESOLVE_SQL)
            .bind(Uuid::nil())
            .bind(manifest)
            .bind(transport)
            .bind(kind)
            .bind(arg1)
            .bind(arg2)
            .bind(self.policy.semantics_sha256())
            .bind(arg3)
            .bind(arg4)
            .bind(self.policy.reviewed_evidence_sha256())
            .bind(self.store.digest())
            .fetch_optional(&self.pool)
            .await?;
        row.map(
            |(generation, store, sha, bytes, version)| -> anyhow::Result<_> {
                ensure!(
                    store == self.store.digest() && bytes >= 0,
                    "selected public artifact store or length differs"
                );
                Ok(Version::new(
                    self.store.clone(),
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
}
async fn read_dependency_lineage(
    tx: &mut Transaction<'_, Postgres>,
    verification_id: Uuid,
    pending: bool,
    count: i32,
) -> anyhow::Result<Vec<RegistryDependencyEvidence>> {
    let rows:Vec<(i32,serde_json::Value)>=sqlx::query_as("select ordinal,evidence from registry_package_dependency_links where scope_id=$1 and verification_id=$2 and pending=$3 order by ordinal")
        .bind(Uuid::nil()).bind(verification_id).bind(pending).fetch_all(&mut **tx).await?;
    ensure!(
        (0..=5).contains(&count)
            && rows.len() == count as usize
            && rows
                .iter()
                .enumerate()
                .all(|(i, (ordinal, _))| *ordinal == i as i32),
        "immutable dependency lineage roster incomplete"
    );
    rows.into_iter()
        .map(|(_, v)| Ok(serde_json::from_value(v)?))
        .collect()
}

fn artifact_args(
    artifact: PublicArtifact<'_>,
) -> Option<(&'static str, String, String, String, String)> {
    let empty = String::new;
    Some(match artifact {
        PublicArtifact::Manifest => ("manifest", empty(), empty(), empty(), empty()),
        PublicArtifact::SourceTree => ("source", empty(), empty(), empty(), empty()),
        PublicArtifact::ToolchainManifest => ("toolchain", empty(), empty(), empty(), empty()),
        PublicArtifact::BuildProfile => ("profile", empty(), empty(), empty(), empty()),
        PublicArtifact::File(path) if path.len() <= 4096 => {
            ("file", path.into(), empty(), empty(), empty())
        }
        PublicArtifact::ModuleView(module) if module.len() <= 512 => {
            ("view", module.into(), empty(), empty(), empty())
        }
        PublicArtifact::Transport => ("transport", empty(), empty(), empty(), empty()),
        PublicArtifact::Mapping => ("mapping", empty(), empty(), empty(), empty()),
        PublicArtifact::Archive {
            input_hash,
            lake_hash,
        } if hex64(input_hash) && hex64(lake_hash) => (
            "archive",
            input_hash.into(),
            lake_hash.into(),
            empty(),
            empty(),
        ),
        PublicArtifact::Coverage {
            verification_id,
            attestation_sha256,
        } if is_sha256(attestation_sha256) => (
            "coverage",
            verification_id.to_string(),
            attestation_sha256.into(),
            empty(),
            empty(),
        ),
        PublicArtifact::SyntheticRoot {
            verification_id,
            attestation_sha256,
        } if is_sha256(attestation_sha256) => (
            "root",
            verification_id.to_string(),
            attestation_sha256.into(),
            empty(),
            empty(),
        ),
        PublicArtifact::CoverageView {
            verification_id,
            attestation_sha256,
            observer,
            target,
        } if is_sha256(attestation_sha256) && target.len() <= 512 => (
            "coverage-view",
            verification_id.to_string(),
            attestation_sha256.into(),
            observer.as_str().into(),
            target.into(),
        ),
        _ => return None,
    })
}
fn hex64(s: &str) -> bool {
    s.len() == 16
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
async fn insert_links(
    tx: &mut Transaction<'_, Postgres>,
    scope: Uuid,
    manifest: &str,
    links: &[Link],
    views: bool,
) -> anyhow::Result<()> {
    let sql = if views {
        "insert into registry_package_module_views(scope_id,manifest_sha256,module,sha256,bytes) "
    } else {
        "insert into registry_package_files(scope_id,manifest_sha256,path,sha256,bytes) "
    };
    for chunk in links.chunks(512) {
        let mut q = QueryBuilder::<Postgres>::new(sql);
        q.push_values(chunk, |mut row, a| {
            row.push_bind(scope)
                .push_bind(manifest)
                .push_bind(&a.name)
                .push_bind(&a.sha256)
                .push_bind(a.bytes);
        });
        q.build().execute(&mut **tx).await?;
    }
    Ok(())
}
const RESOLVE_SQL:&str="with eligible as materialized (
 select * from registry_package_current_admissions where scope_id=$1 and manifest_sha256=$2 and transport_sha256=$3 and source_policy_sha256=$7 and source_review_sha256=any($10) and registry_package_lineage_allowed(verification_id,false,dependency_count,$7,$10,$11,signing_key_sha256)
), logical as (
 select manifest_sha256 as sha256,manifest_bytes as bytes from registry_package_versions where scope_id=$1 and manifest_sha256=$2 and $4='manifest'
 union all select source_tree_sha256,source_tree_bytes from registry_package_versions where scope_id=$1 and manifest_sha256=$2 and $4='source'
 union all select toolchain_manifest_sha256,toolchain_manifest_bytes from registry_package_versions where scope_id=$1 and manifest_sha256=$2 and $4='toolchain'
 union all select build_profile_sha256,build_profile_bytes from registry_package_versions where scope_id=$1 and manifest_sha256=$2 and $4='profile'
 union all select sha256,bytes from registry_package_files where scope_id=$1 and manifest_sha256=$2 and $4='file' and path=$5
 union all select sha256,bytes from registry_package_module_views where scope_id=$1 and manifest_sha256=$2 and $4='view' and module=$5
 union all select transport_sha256,transport_bytes from registry_package_transports where scope_id=$1 and manifest_sha256=$2 and transport_sha256=$3 and $4='transport'
 union all select mapping_sha256,mapping_bytes from registry_package_transports where scope_id=$1 and manifest_sha256=$2 and transport_sha256=$3 and $4='mapping'
 union all select sha256,bytes from registry_package_archives where scope_id=$1 and manifest_sha256=$2 and transport_sha256=$3 and $4='archive' and input_hash=$5 and lake_hash=$6
 union all select coverage_sha256,coverage_bytes from eligible where $4='coverage' and verification_id::text=$5 and attestation_sha256=$6
 union all select root_olean_sha256,root_olean_bytes from eligible where $4='root' and verification_id::text=$5 and attestation_sha256=$6
 union all select v.sha256,v.bytes from registry_package_coverage_views v join eligible a using (scope_id,manifest_sha256,transport_sha256,verification_id) where $4='coverage-view' and a.verification_id::text=$5 and a.attestation_sha256=$6 and v.observer=$8 and v.target=$9
) select s.generation,s.store_id,s.sha256,s.bytes,s.version_id from logical l join registry_artifact_selections s on s.scope_id=$1 and s.sha256=l.sha256 and s.bytes=l.bytes where exists(select 1 from eligible)";
