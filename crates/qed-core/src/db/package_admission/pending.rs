//! Durable capture waiting for exact signed admission. These locators are for the trusted
//! coordinator's evidence retrieval only; the public delivery index never reads them.

use anyhow::{Context as _, ensure};
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder, Transaction};
use uuid::Uuid;

use super::{
    CurrentSourcePolicy, PackageObserver, PendingCaptureInput, PublicSourceEntitlement,
    RedistributionLicense,
    identity::{ValidatedCapture, validate_capture},
    read_dependency_lineage,
};
use crate::{
    log::MAX_INCLUSION_SUFFIX,
    module::is_sha256,
    package::{
        RegistryDependencyEvidence, Scope,
        artifacts::{
            ArtifactDigest, StoreId, Version,
            allocated::{AllocationKey, AllocationVersion},
        },
    },
};

const MAX_READY: i64 = 128;

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct PendingCaptureKey {
    pub verification_id: Uuid,
    pub attestation_sha256: String,
}

/// A current database observation, not a signed verification or a persistent verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingCaptureState {
    AwaitingSignedHead,
    /// A bounded covering head exists. Its signature and exact inclusion still require the
    /// separately pinned cryptographic reader before admission.
    ReadyForSignedCheck,
    Admitted,
    PolicyChanged,
    StoreChanged,
    Ineligible,
    HeadBeyondBound,
    AdmissionConflict,
}

/// Logical object inside one exact pending capture. No arbitrary provider path or global
/// 64-bit Lake key is accepted. The pending coordinator is the only reader of this type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingObject {
    Manifest,
    Transport,
    SourceTree,
    ToolchainManifest,
    BuildProfile,
    Mapping,
    Coverage,
    SyntheticRoot,
    File(String),
    ModuleView(String),
    Archive {
        input_hash: String,
        lake_hash: String,
    },
    CoverageView {
        observer: PackageObserver,
        target: String,
    },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingObjectSelection {
    pub object: PendingObject,
    pub version: AllocationVersion,
}

#[derive(Debug)]
pub struct PendingCapture {
    pub key: PendingCaptureKey,
    pub state: PendingCaptureState,
    row: PendingRow,
    objects: Option<Vec<PendingObjectSelection>>,
    dependencies: Option<Vec<RegistryDependencyEvidence>>,
}
impl PendingCapture {
    pub fn manifest_sha256(&self) -> &str {
        &self.row.manifest_sha256
    }
    pub fn transport_sha256(&self) -> &str {
        &self.row.transport_sha256
    }
    pub fn coverage_sha256(&self) -> &str {
        &self.row.coverage_sha256
    }
    pub fn build_key(&self) -> &str {
        &self.row.build_key
    }
    pub fn run_id(&self) -> Uuid {
        self.row.run_id
    }
    /// Exact internal allocation versions for readback after a covering-head observation.
    /// The pending record itself never authorizes a public delivery. Check signed evidence and
    /// revalidate all descriptors before the separate public admission transaction.
    pub fn dependencies(&self) -> Option<&[RegistryDependencyEvidence]> {
        self.dependencies.as_deref()
    }
    pub fn objects(&self) -> Option<&[PendingObjectSelection]> {
        self.objects.as_deref()
    }
    pub fn artifact(&self, object: &PendingObject) -> Option<&AllocationVersion> {
        self.objects()?
            .iter()
            .find(|r| &r.object == object)
            .map(|r| &r.version)
    }
    pub fn entitlement(&self) -> Option<PublicSourceEntitlement<'_>> {
        if self.state != PendingCaptureState::ReadyForSignedCheck {
            return None;
        }
        let license = match self.row.spdx_id.as_str() {
            "MIT" => RedistributionLicense::Mit,
            "Apache-2.0" => RedistributionLicense::Apache20,
            "BSD-2-Clause" => RedistributionLicense::Bsd2Clause,
            "BSD-3-Clause" => RedistributionLicense::Bsd3Clause,
            _ => return None,
        };
        Some(PublicSourceEntitlement {
            repository: &self.row.repository,
            commit: &self.row.commit,
            subdirectory: &self.row.subdirectory,
            source_tree_sha256: &self.row.source_tree_sha256,
            license,
            policy_sha256: &self.row.source_policy_sha256,
            review_evidence_sha256: &self.row.source_review_sha256,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
struct PendingRow {
    verification_id: Uuid,
    run_id: Uuid,
    attestation_sha256: String,
    log_entry_seq: i64,
    log_entry_sha256: String,
    store_id: String,
    build_key: String,
    manifest_sha256: String,
    manifest_bytes: i64,
    transport_sha256: String,
    transport_bytes: i64,
    source_tree_sha256: String,
    source_tree_bytes: i64,
    toolchain_manifest_sha256: String,
    toolchain_manifest_bytes: i64,
    build_profile_sha256: String,
    build_profile_bytes: i64,
    mapping_sha256: String,
    mapping_bytes: i64,
    coverage_sha256: String,
    coverage_bytes: i64,
    root_olean_sha256: String,
    root_olean_bytes: i64,
    repository: String,
    subdirectory: String,
    project_key: String,
    commit: String,
    toolchain: String,
    source_lock_sha256: String,
    closure_sha256: String,
    spdx_id: String,
    source_policy_sha256: String,
    source_review_sha256: String,
    file_count: i32,
    module_count: i32,
    dependency_count: i32,
}
impl PendingRow {
    fn from_capture(c: &ValidatedCapture, store: &StoreId, log: (i64, String)) -> Self {
        let v = &c.version;
        let r = &c.record;
        let t = &c.transport;
        Self {
            verification_id: r.verification_id,
            run_id: r.run_id,
            attestation_sha256: r.attestation_sha256.clone(),
            log_entry_seq: log.0,
            log_entry_sha256: log.1,
            store_id: store.digest().into(),
            build_key: v.build_key.clone(),
            manifest_sha256: r.manifest_sha256.clone(),
            manifest_bytes: v.manifest_bytes,
            transport_sha256: r.transport_sha256.clone(),
            transport_bytes: t.transport_bytes,
            source_tree_sha256: v.source_tree_sha256.clone(),
            source_tree_bytes: v.source_tree_bytes,
            toolchain_manifest_sha256: v.toolchain_manifest_sha256.clone(),
            toolchain_manifest_bytes: v.toolchain_manifest_bytes,
            build_profile_sha256: v.build_profile_sha256.clone(),
            build_profile_bytes: v.build_profile_bytes,
            mapping_sha256: t.mapping_sha256.clone(),
            mapping_bytes: t.mapping_bytes,
            coverage_sha256: r.coverage_sha256.clone(),
            coverage_bytes: r.coverage_bytes,
            root_olean_sha256: r.root_olean_sha256.clone(),
            root_olean_bytes: r.root_olean_bytes,
            repository: r.repository.clone(),
            subdirectory: r.subdirectory.clone(),
            project_key: v.project_key.clone(),
            commit: v.commit.clone(),
            toolchain: v.toolchain.clone(),
            source_lock_sha256: v.source_lock_sha256.clone(),
            closure_sha256: r.closure_sha256.clone(),
            spdx_id: r.spdx_id.clone(),
            source_policy_sha256: r.source_policy_sha256.clone(),
            source_review_sha256: r.source_review_sha256.clone(),
            file_count: v.file_count,
            module_count: v.view_count,
            dependency_count: c.dependencies.len() as i32,
        }
    }
    fn key(&self) -> PendingCaptureKey {
        PendingCaptureKey {
            verification_id: self.verification_id,
            attestation_sha256: self.attestation_sha256.clone(),
        }
    }
    fn expected_count(&self) -> usize {
        self.file_count as usize + 4 * self.module_count as usize + 10
    }
}
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
struct ObjectRow {
    kind: String,
    slot: String,
    qualifier: String,
    sha256: String,
    bytes: i64,
}
impl ObjectRow {
    fn new(kind: &str, slot: &str, qualifier: &str, sha256: &str, bytes: i64) -> Self {
        Self {
            kind: kind.into(),
            slot: slot.into(),
            qualifier: qualifier.into(),
            sha256: sha256.into(),
            bytes,
        }
    }
    fn logical_key(&self) -> (&str, &str, &str) {
        (&self.kind, &self.slot, &self.qualifier)
    }
    fn object(&self) -> anyhow::Result<PendingObject> {
        Ok(match self.kind.as_str() {
            "manifest" => PendingObject::Manifest,
            "transport" => PendingObject::Transport,
            "source_tree" => PendingObject::SourceTree,
            "toolchain_manifest" => PendingObject::ToolchainManifest,
            "build_profile" => PendingObject::BuildProfile,
            "mapping" => PendingObject::Mapping,
            "coverage" => PendingObject::Coverage,
            "synthetic_root" => PendingObject::SyntheticRoot,
            "file" => PendingObject::File(self.slot.clone()),
            "module_view" => PendingObject::ModuleView(self.slot.clone()),
            "archive" => PendingObject::Archive {
                input_hash: self.slot.clone(),
                lake_hash: self.qualifier.clone(),
            },
            "coverage_view" => PendingObject::CoverageView {
                observer: match self.slot.as_str() {
                    "lean" => PackageObserver::Lean,
                    "lean4_lean" => PackageObserver::Lean4Lean,
                    _ => anyhow::bail!("invalid pending observer"),
                },
                target: self.qualifier.clone(),
            },
            _ => anyhow::bail!("invalid pending object kind"),
        })
    }
}
fn expected_objects(c: &ValidatedCapture, p: &PendingRow) -> anyhow::Result<Vec<ObjectRow>> {
    let mut rows = Vec::with_capacity(p.expected_count());
    for (kind, sha, bytes) in [
        ("manifest", &p.manifest_sha256, p.manifest_bytes),
        ("transport", &p.transport_sha256, p.transport_bytes),
        ("source_tree", &p.source_tree_sha256, p.source_tree_bytes),
        (
            "toolchain_manifest",
            &p.toolchain_manifest_sha256,
            p.toolchain_manifest_bytes,
        ),
        (
            "build_profile",
            &p.build_profile_sha256,
            p.build_profile_bytes,
        ),
        ("mapping", &p.mapping_sha256, p.mapping_bytes),
        ("coverage", &p.coverage_sha256, p.coverage_bytes),
        ("synthetic_root", &p.root_olean_sha256, p.root_olean_bytes),
    ] {
        rows.push(ObjectRow::new(kind, "", "", sha, bytes));
    }
    for f in &c.files {
        rows.push(ObjectRow::new("file", &f.name, "", &f.sha256, f.bytes));
    }
    for v in &c.views {
        rows.push(ObjectRow::new(
            "module_view",
            &v.name,
            "",
            &v.sha256,
            v.bytes,
        ));
    }
    for a in &c.archives {
        rows.push(ObjectRow::new(
            "archive",
            &a.input_hash,
            &a.lake_hash,
            &a.sha256,
            a.bytes,
        ));
    }
    for v in &c.coverage_views {
        rows.push(ObjectRow::new(
            "coverage_view",
            &v.observer,
            &v.target,
            &v.sha256,
            v.bytes,
        ));
    }
    rows.sort_by(|a, b| a.logical_key().cmp(&b.logical_key()));
    ensure!(
        rows.len() == p.expected_count()
            && rows
                .windows(2)
                .all(|w| w[0].logical_key() < w[1].logical_key()),
        "pending logical object roster differs"
    );
    Ok(rows)
}

/// Trusted worker-only pending capture index. Neither the site nor the signed public delivery
/// adapter reads these rows. The policy semantics and exact currently reviewed source decisions
/// come from configuration, not from a request or the pending row itself.
pub struct PendingPackageIndex {
    pool: PgPool,
    store: StoreId,
    policy: CurrentSourcePolicy,
}
impl PendingPackageIndex {
    pub fn new(pool: PgPool, store: StoreId, policy: CurrentSourcePolicy) -> anyhow::Result<Self> {
        Ok(Self {
            pool,
            store,
            policy,
        })
    }

    /// Record the complete exact capture after the ordinary proof record/log entry and every
    /// immutable selected artifact are durable. No signed head is required yet.
    pub async fn record(
        &self,
        input: PendingCaptureInput<'_>,
    ) -> anyhow::Result<PendingCaptureKey> {
        let c = validate_capture(input)?;
        ensure!(
            self.policy.allows(
                &c.record.source_policy_sha256,
                &c.record.source_review_sha256
            ),
            "reviewed pending source policy is not current"
        );
        let scope = Uuid::nil();
        let r = &c.record;
        let v = &c.version;
        let mut tx = self.pool.begin().await?;
        sqlx::query("select pg_advisory_xact_lock(hashtextextended('registry-pending:' || $1::uuid::text,0))").bind(r.verification_id).execute(&mut *tx).await?;
        let log:Option<(i64,String)>=sqlx::query_as("select l.seq,l.entry_sha256 from registry_package_public_runs r join log_entries l on l.verification_id=r.verification_id and l.attestation_sha256=r.attestation_sha256 where r.verification_id=$1 and r.run_id=$2 and r.attestation_sha256=$3 and r.project_key=$4 and r.commit=$5 and r.toolchain=$6 and r.source_lock_sha256=$7").bind(r.verification_id).bind(r.run_id).bind(&r.attestation_sha256).bind(&v.project_key).bind(&v.commit).bind(&v.toolchain).bind(&v.source_lock_sha256).fetch_optional(&mut *tx).await?;
        let log = log.context("pending package public proof or log entry differs")?;
        ensure!(
            log.0 > 0 && is_sha256(&log.1),
            "invalid pending log identity"
        );
        let wanted: Vec<_> = c.selection.keys().map(String::as_str).collect();
        let selected:Vec<(String,i64,String)>=sqlx::query_as("select sha256,bytes,store_id from registry_artifact_selections where scope_id=$1 and sha256=any($2)").bind(scope).bind(wanted).fetch_all(&mut *tx).await?;
        ensure!(
            selected.len() == c.selection.len()
                && selected
                    .iter()
                    .all(|(sha, bytes, store)| c.selection.get(sha) == Some(bytes)
                        && store == self.store.digest()),
            "required pending exact public artifact selection missing or differs"
        );
        let row = PendingRow::from_capture(&c, &self.store, log);
        let objects = expected_objects(&c, &row)?;
        let old: Option<PendingRow> = sqlx::query_as(
            "select * from registry_package_pending where scope_id=$1 and verification_id=$2",
        )
        .bind(scope)
        .bind(row.verification_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(old) = old {
            ensure!(old == row, "immutable pending package differs");
        } else {
            insert_objects(&mut tx, &row, &objects).await?;
            for (ordinal, child) in c.dependencies.iter().enumerate() {
                sqlx::query("insert into registry_package_pending_dependencies(scope_id,verification_id,attestation_sha256,ordinal,child_manifest_sha256,child_transport_sha256,child_verification_id,evidence) values($1,$2,$3,$4,$5,$6,$7,$8)")
                    .bind(scope).bind(row.verification_id).bind(&row.attestation_sha256).bind(ordinal as i32).bind(&child.manifest_sha256).bind(&child.transport_sha256).bind(child.verification_id).bind(serde_json::to_value(child)?).execute(&mut *tx).await?;
            }
            insert_pending(&mut tx, &row).await?;
        }
        let mut stored:Vec<ObjectRow>=sqlx::query_as("select kind,slot,qualifier,sha256,bytes from registry_package_pending_objects where scope_id=$1 and verification_id=$2 and attestation_sha256=$3").bind(scope).bind(row.verification_id).bind(&row.attestation_sha256).fetch_all(&mut *tx).await?;
        stored.sort_by(|a, b| a.logical_key().cmp(&b.logical_key()));
        ensure!(stored == objects, "immutable pending object index differs");
        ensure!(
            read_dependency_lineage(&mut tx, row.verification_id, true, row.dependency_count)
                .await?
                == c.dependencies,
            "immutable pending dependency roster differs"
        );
        let current:bool=sqlx::query_scalar("select exists(select 1 from registry_package_current_pending p where p.scope_id=$1 and p.verification_id=$2 and registry_package_lineage_allowed(p.verification_id,true,p.dependency_count,$3,$4,$5,(select signing_key_sha256 from registry_package_active_policy where singleton and enabled)))")
            .bind(scope).bind(row.verification_id).bind(self.policy.semantics_sha256()).bind(self.policy.reviewed_evidence_sha256()).bind(self.store.digest()).fetch_one(&mut *tx).await?;
        ensure!(
            current,
            "pending package or child admission no longer current"
        );
        tx.commit().await?;
        Ok(row.key())
    }

    /// A bounded, deterministic sweep of exact eligible captures with a candidate covering
    /// head. Readiness does not verify the head or establish admission. The trusted resolver
    /// must retrieve exact signed evidence under its independently pinned key.
    pub async fn ready(&self, limit: i64) -> anyhow::Result<Vec<PendingCaptureKey>> {
        self.ready_after(limit, None).await
    }

    /// Continue an internal sweep after an exact retained key, even if that capture is no
    /// longer eligible. This avoids permanently blocked early entries starving later ones.
    pub async fn ready_after(
        &self,
        limit: i64,
        after: Option<&PendingCaptureKey>,
    ) -> anyhow::Result<Vec<PendingCaptureKey>> {
        ensure!(
            (1..=MAX_READY).contains(&limit),
            "pending capture list bound exceeded"
        );
        let (seq, id) = if let Some(after) = after {
            let seq: i64 = sqlx::query_scalar("select log_entry_seq from registry_package_pending where scope_id=$1 and verification_id=$2 and attestation_sha256=$3")
                .bind(Uuid::nil()).bind(after.verification_id).bind(&after.attestation_sha256)
                .fetch_one(&self.pool).await.context("pending sweep cursor is not an exact retained capture")?;
            (Some(seq), Some(after.verification_id))
        } else {
            (None, None)
        };
        Ok(sqlx::query_as("select p.verification_id,p.attestation_sha256 from registry_package_current_pending p where p.scope_id=$1 and p.source_policy_sha256=$2 and p.source_review_sha256=any($3) and p.store_id=$4 and registry_package_lineage_allowed(p.verification_id,true,p.dependency_count,$2,$3,$4,(select signing_key_sha256 from registry_package_active_policy where singleton and enabled)) and not exists(select 1 from registry_package_admissions a where a.verification_id=p.verification_id) and exists(select 1 from log_heads h where h.seq>=p.log_entry_seq and h.seq-p.log_entry_seq<$5) and ($7::bigint is null or (p.log_entry_seq,p.verification_id)>($7,$8::uuid)) order by p.log_entry_seq,p.verification_id limit $6").bind(Uuid::nil()).bind(self.policy.semantics_sha256()).bind(self.policy.reviewed_evidence_sha256()).bind(self.store.digest()).bind(MAX_INCLUSION_SUFFIX as i64).bind(limit).bind(seq).bind(id).fetch_all(&self.pool).await?)
    }

    /// Read exact immutable pending locators and the current eligibility state in one read
    /// snapshot. Only ReadyForSignedCheck returns internal object versions; every other state
    /// requires no readback. Recheck signed evidence and policy during the later admission.
    pub async fn fetch(&self, key: &PendingCaptureKey) -> anyhow::Result<Option<PendingCapture>> {
        if key.verification_id.is_nil() || !is_sha256(&key.attestation_sha256) {
            return Ok(None);
        };
        let mut tx = self.pool.begin().await?;
        sqlx::query("set transaction isolation level repeatable read read only")
            .execute(&mut *tx)
            .await?;
        let row:Option<PendingRow>=sqlx::query_as("select * from registry_package_pending where scope_id=$1 and verification_id=$2 and attestation_sha256=$3").bind(Uuid::nil()).bind(key.verification_id).bind(&key.attestation_sha256).fetch_optional(&mut *tx).await?;
        let Some(row) = row else { return Ok(None) };
        let state = if !self
            .policy
            .allows(&row.source_policy_sha256, &row.source_review_sha256)
        {
            PendingCaptureState::PolicyChanged
        } else if row.store_id != self.store.digest() {
            PendingCaptureState::StoreChanged
        } else {
            let eligible:bool=sqlx::query_scalar("select exists(select 1 from registry_package_current_pending where scope_id=$1 and verification_id=$2 and attestation_sha256=$3 and registry_package_lineage_allowed(verification_id,true,dependency_count,$4,$5,$6,(select signing_key_sha256 from registry_package_active_policy where singleton and enabled)))").bind(Uuid::nil()).bind(row.verification_id).bind(&row.attestation_sha256).bind(self.policy.semantics_sha256()).bind(self.policy.reviewed_evidence_sha256()).bind(self.store.digest()).fetch_one(&mut *tx).await?;
            if !eligible {
                PendingCaptureState::Ineligible
            } else {
                let admitted:bool=sqlx::query_scalar("select exists(select 1 from registry_package_current_admissions where scope_id=$1 and verification_id=$2 and attestation_sha256=$3 and manifest_sha256=$4 and transport_sha256=$5 and coverage_sha256=$6 and source_policy_sha256=$7 and source_review_sha256=$8 and run_id=$9 and log_entry_seq=$10 and log_entry_sha256=$11 and coverage_bytes=$12 and root_olean_sha256=$13 and root_olean_bytes=$14 and closure_sha256=$15 and spdx_id=$16 and dependency_count=$17)").bind(Uuid::nil()).bind(row.verification_id).bind(&row.attestation_sha256).bind(&row.manifest_sha256).bind(&row.transport_sha256).bind(&row.coverage_sha256).bind(&row.source_policy_sha256).bind(&row.source_review_sha256).bind(row.run_id).bind(row.log_entry_seq).bind(&row.log_entry_sha256).bind(row.coverage_bytes).bind(&row.root_olean_sha256).bind(row.root_olean_bytes).bind(&row.closure_sha256).bind(&row.spdx_id).bind(row.dependency_count).fetch_one(&mut *tx).await?;
                let any_admission:bool=sqlx::query_scalar("select exists(select 1 from registry_package_admissions where verification_id=$1)").bind(row.verification_id).fetch_one(&mut *tx).await?;
                if admitted {
                    PendingCaptureState::Admitted
                } else if any_admission {
                    PendingCaptureState::AdmissionConflict
                } else {
                    let head: Option<i64> = sqlx::query_scalar(
                        "select seq from log_heads where seq >= $1 order by seq limit 1",
                    )
                    .bind(row.log_entry_seq)
                    .fetch_optional(&mut *tx)
                    .await?;
                    match head {
                        None => PendingCaptureState::AwaitingSignedHead,
                        Some(seq) if seq - row.log_entry_seq < MAX_INCLUSION_SUFFIX as i64 => {
                            PendingCaptureState::ReadyForSignedCheck
                        }
                        Some(_) => PendingCaptureState::HeadBeyondBound,
                    }
                }
            }
        };
        let objects = if state == PendingCaptureState::ReadyForSignedCheck {
            Some(self.read_objects(&mut tx, &row).await?)
        } else {
            None
        };
        let dependencies = if state == PendingCaptureState::ReadyForSignedCheck {
            Some(
                read_dependency_lineage(&mut tx, row.verification_id, true, row.dependency_count)
                    .await?,
            )
        } else {
            None
        };
        tx.commit().await?;
        Ok(Some(PendingCapture {
            key: row.key(),
            state,
            row,
            objects,
            dependencies,
        }))
    }
    async fn read_objects(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        row: &PendingRow,
    ) -> anyhow::Result<Vec<PendingObjectSelection>> {
        #[derive(FromRow)]
        struct SelectedObject {
            #[sqlx(flatten)]
            object: ObjectRow,
            generation: Uuid,
            store_id: String,
            version_id: String,
        }
        let mut rows:Vec<SelectedObject>=sqlx::query_as("select o.kind,o.slot,o.qualifier,o.sha256,o.bytes,s.generation,s.store_id,s.version_id from registry_package_pending_objects o join registry_artifact_selections s on s.scope_id=o.scope_id and s.sha256=o.sha256 and s.bytes=o.bytes where o.scope_id=$1 and o.verification_id=$2 and o.attestation_sha256=$3").bind(Uuid::nil()).bind(row.verification_id).bind(&row.attestation_sha256).fetch_all(&mut **tx).await?;
        ensure!(
            rows.len() == row.expected_count(),
            "pending exact object index incomplete"
        );
        rows.sort_by(|a, b| a.object.logical_key().cmp(&b.object.logical_key()));
        rows.into_iter()
            .map(|r| {
                ensure!(
                    r.store_id == self.store.digest() && r.object.bytes >= 0,
                    "pending exact object store or length differs"
                );
                let object = r.object.object()?;
                let version = Version::new(
                    self.store.clone(),
                    AllocationKey::new(
                        Scope::Public,
                        r.generation,
                        ArtifactDigest::new(r.object.sha256, r.object.bytes as u64)?,
                    )?,
                    r.version_id,
                )?;
                Ok(PendingObjectSelection { object, version })
            })
            .collect()
    }
}

async fn insert_objects(
    tx: &mut Transaction<'_, Postgres>,
    row: &PendingRow,
    objects: &[ObjectRow],
) -> anyhow::Result<()> {
    for chunk in objects.chunks(512) {
        let mut q = QueryBuilder::<Postgres>::new(
            "insert into registry_package_pending_objects(scope_id,verification_id,attestation_sha256,kind,slot,qualifier,sha256,bytes) ",
        );
        q.push_values(chunk, |mut b, o| {
            b.push_bind(Uuid::nil())
                .push_bind(row.verification_id)
                .push_bind(&row.attestation_sha256)
                .push_bind(&o.kind)
                .push_bind(&o.slot)
                .push_bind(&o.qualifier)
                .push_bind(&o.sha256)
                .push_bind(o.bytes);
        });
        q.build().execute(&mut **tx).await?;
    }
    Ok(())
}
async fn insert_pending(tx: &mut Transaction<'_, Postgres>, r: &PendingRow) -> anyhow::Result<()> {
    sqlx::query("insert into registry_package_pending(scope_id,verification_id,run_id,attestation_sha256,log_entry_seq,log_entry_sha256,store_id,build_key,manifest_sha256,manifest_bytes,transport_sha256,transport_bytes,source_tree_sha256,source_tree_bytes,toolchain_manifest_sha256,toolchain_manifest_bytes,build_profile_sha256,build_profile_bytes,mapping_sha256,mapping_bytes,coverage_sha256,coverage_bytes,root_olean_sha256,root_olean_bytes,repository,subdirectory,project_key,commit,toolchain,source_lock_sha256,closure_sha256,spdx_id,source_policy_sha256,source_review_sha256,file_count,module_count,dependency_count) values($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24,$25,$26,$27,$28,$29,$30,$31,$32,$33,$34,$35,$36,$37)")
        .bind(Uuid::nil()).bind(r.verification_id).bind(r.run_id).bind(&r.attestation_sha256).bind(r.log_entry_seq).bind(&r.log_entry_sha256).bind(&r.store_id).bind(&r.build_key).bind(&r.manifest_sha256).bind(r.manifest_bytes).bind(&r.transport_sha256).bind(r.transport_bytes).bind(&r.source_tree_sha256).bind(r.source_tree_bytes).bind(&r.toolchain_manifest_sha256).bind(r.toolchain_manifest_bytes).bind(&r.build_profile_sha256).bind(r.build_profile_bytes).bind(&r.mapping_sha256).bind(r.mapping_bytes).bind(&r.coverage_sha256).bind(r.coverage_bytes).bind(&r.root_olean_sha256).bind(r.root_olean_bytes).bind(&r.repository).bind(&r.subdirectory).bind(&r.project_key).bind(&r.commit).bind(&r.toolchain).bind(&r.source_lock_sha256).bind(&r.closure_sha256).bind(&r.spdx_id).bind(&r.source_policy_sha256).bind(&r.source_review_sha256).bind(r.file_count).bind(r.module_count).bind(r.dependency_count).execute(&mut **tx).await?;
    Ok(())
}
