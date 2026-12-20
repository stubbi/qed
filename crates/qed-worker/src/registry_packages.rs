//! Trusted public registry producer and immutable artifact storage adapters.
//!
//! Only the operator's exact source and storage policies enable capture. Until
//! signed package admission completes, a captured byte has no delivery URL.

use crate::config::{Blobs, Config, Environments};
use anyhow::{Context as _, ensure};
use futures::{StreamExt, TryStreamExt};
use qed_core::{
    db::{
        dependency_evidence::{PublicProjectEvidenceRequest, public_project_log_evidence},
        package_admission::{
            AdmissionInput, CurrentSourcePolicy, DependentAdmissionInput, PendingCapture,
            PendingCaptureInput, PendingCaptureKey, PendingCaptureState, PendingObject,
            PendingPackageIndex, PublicArtifact, PublicPackageAdmission, PublicPackageIndex,
            PublicPackageReader, PublicSourceEntitlement, RedistributionLicense,
            RegistryAdmissionDependency,
        },
        package_artifacts::PgAllocationRecords,
        registry::CandidateInput,
    },
    package::{
        ArtifactRole, LakeGitPin, LakeMapping, LakeSourcePins, LakeTransport,
        MAX_REGISTRY_CAPTURE_DEPENDENCIES, PackageVersion, RegistryBuildProfile, RegistryPolicy,
        RegistrySourceRule, Scope, SourceTree, SourceTreeEntry, ToolchainManifest,
        artifacts::{
            ArtifactDigest, ArtifactStream,
            allocated::{
                AllocationPort, Allocations, WriterFence, read_verified_bytes,
                s3::{
                    MAX_SINGLE_PUT_BYTES, S3AllocationConfig, S3AllocationCredentials,
                    S3AllocationPort,
                },
            },
        },
    },
};
use qed_verify::{
    env::Environment,
    pipeline::{
        RegistryDependencyBudget, RegistryDependencyEvidence, RegistryDependencyResolver,
        RegistryDependencySelection, RegistryPackageCapture, RegistryProducerProfile,
    },
    registry_artifacts::RegistryArtifact,
    spec::ProjectSpec,
    telemetry::StrictDependencyReadback,
};
use sqlx::PgPool;
use std::{collections::BTreeMap, path::Path, time::Duration};
use uuid::Uuid;

const LEAN_RELEASE: &str = "leanprover/lean4:v4.33.1";
const DISTRIBUTION_SHA256: &str =
    "890afd185370f85666025b883914ab4f4b339136f8c96167b69cfb62aecaf235";
const MAX_TOOLCHAIN_MANIFEST_BYTES: u64 = 32 << 20;
const PUT_CHUNK: usize = 256 << 10;
const STORE_TIMEOUT: Duration = Duration::from_secs(300);

fn check_capture(
    rule: &RegistrySourceRule,
    capture: &RegistryPackageCapture,
) -> anyhow::Result<()> {
    let build = &capture.assembled.manifest.build;
    ensure!(
        build.repository == rule.repository
            && build.commit == rule.commit
            && build.subdirectory == rule.subdirectory
            && capture.source_tree.digest()? == build.source_tree_sha256,
        "public package source differs from its reviewed entitlement"
    );
    ensure!(capture.source_tree.entries.iter().any(|entry| matches!(entry, SourceTreeEntry::File {path, sha256, ..} if path == "LICENSE" && sha256 == &rule.licence_sha256)),
            "public package licence bytes differ from the reviewed entitlement");
    Ok(())
}

pub struct RegistryStorage {
    port: S3AllocationPort,
    records: PgAllocationRecords,
}

impl RegistryStorage {
    pub fn new(config: &Config, pool: PgPool) -> anyhow::Result<Self> {
        let Blobs::S3 {
            bucket,
            region,
            endpoint: Some(endpoint),
            prefix,
            ..
        } = &config.blobs
        else {
            anyhow::bail!("the registry requires the qualified versioned artifact storage")
        };
        ensure!(
            prefix.is_empty(),
            "registry allocation namespace requires the dedicated unprefixed artifact bucket"
        );
        let credentials = S3AllocationCredentials {
            access_key_id: std::env::var("AWS_ACCESS_KEY_ID")
                .context("registry artifact access key is unavailable")?,
            secret_access_key: std::env::var("AWS_SECRET_ACCESS_KEY")
                .context("registry artifact credential is unavailable")?,
            session_token: std::env::var("AWS_SESSION_TOKEN").ok(),
        };
        let port = S3AllocationPort::new(
            S3AllocationConfig {
                endpoint: endpoint.clone(),
                region: region.clone(),
                bucket: bucket.clone(),
                scope: Scope::Public,
            },
            credentials,
        )?;
        let records = PgAllocationRecords::new(pool, Scope::Public, port.store_id().clone())?;
        Ok(Self { port, records })
    }
    pub fn store_id(&self) -> &str {
        self.port.store_id().digest()
    }
    fn allocations(&self) -> anyhow::Result<Allocations<'_>> {
        Ok(Allocations::new(&self.port, &self.records, STORE_TIMEOUT)?)
    }
    async fn upload_bytes(
        &self,
        writer: WriterFence,
        expected: ArtifactDigest,
        bytes: Vec<u8>,
    ) -> anyhow::Result<()> {
        let allocations = self.allocations()?;
        let chunks: Vec<_> = bytes
            .chunks(PUT_CHUNK)
            .map(|chunk| Ok(chunk.to_vec()))
            .collect();
        let source: ArtifactStream = Box::pin(futures::stream::iter(chunks));
        let receipt = allocations
            .begin_upload(Scope::Public, writer, expected, source)
            .await?;
        allocations.verify_and_select(&receipt).await?;
        Ok(())
    }
    async fn read_pending(
        &self,
        capture: &PendingCapture,
        object: &PendingObject,
    ) -> anyhow::Result<Vec<u8>> {
        let version = capture
            .artifact(object)
            .context("exact pending package selection missing")?;
        Ok(read_verified_bytes(
            &self.port,
            version,
            MAX_SINGLE_PUT_BYTES,
            Duration::from_secs(30),
        )
        .await?)
    }
    pub async fn qualify(&self) -> anyhow::Result<()> {
        // No registry admission or verdict: a single non-sensitive allocation
        // establishes actual versioned write/receipt/readback/selection behavior.
        let run = Uuid::new_v4();
        let bytes = format!("qed.registry-storage-qualification/v1:{run}\n").into_bytes();
        let expected = ArtifactDigest::new(qed_core::sha256_hex(&bytes), bytes.len() as u64)?;
        let writer = self
            .records
            .acquire_writer(run, Duration::from_secs(600))
            .await?;
        self.upload_bytes(writer, expected.clone(), bytes).await?;
        ensure!(
            self.allocations()?
                .lookup(Scope::Public, expected)
                .await?
                .is_some(),
            "qualified exact storage selection missing"
        );
        Ok(())
    }
    async fn store_one(
        &self,
        writer: WriterFence,
        artifact: RegistryArtifact,
    ) -> anyhow::Result<()> {
        let expected = artifact.digest().clone();
        if self
            .allocations()?
            .lookup(Scope::Public, expected.clone())
            .await?
            .is_some()
        {
            return Ok(());
        }
        let bytes =
            tokio::task::spawn_blocking(move || artifact.read(MAX_SINGLE_PUT_BYTES)).await??;
        self.upload_bytes(writer, expected, bytes).await
    }
    pub async fn store_capture(
        &self,
        run: Uuid,
        capture: &RegistryPackageCapture,
        work: &Path,
    ) -> anyhow::Result<()> {
        let artifacts = capture.artifacts(work)?;
        ensure!(
            artifacts
                .iter()
                .all(|a| a.digest().bytes() <= MAX_SINGLE_PUT_BYTES),
            "package contains an artifact outside the qualified single-upload limit"
        );
        let writer = self
            .records
            .acquire_writer(run, Duration::from_secs(3600))
            .await?;
        tokio::time::timeout(
            Duration::from_secs(1800),
            futures::stream::iter(artifacts)
                .map(|artifact| self.store_one(writer, artifact))
                .buffer_unordered(4)
                .try_collect::<Vec<_>>(),
        )
        .await??;
        Ok(())
    }
}

pub struct RegistryRuntime {
    pub policy: RegistryPolicy,
    pub storage: RegistryStorage,
    toolchain: ToolchainManifest,
    build: RegistryBuildProfile,
    pending: PendingPackageIndex,
    public: PublicPackageIndex,
    reader: PublicPackageReader,
    pool: PgPool,
}

/// The registry build profile of the verify image the worker runs: the core environment's
/// `verify` pin, which `Environments::bind_verify_image` sets to `QED_VERIFY_IMAGE`. A new verify
/// image is a new profile, and a new verifier too (`crate::refusal`), so a capture the capture
/// policy refused is final for its profile.
pub(crate) fn build_profile(environments: &Environments) -> anyhow::Result<RegistryBuildProfile> {
    let (env, _, _) = environments
        .by_id
        .get("v4.33.1-core")
        .context("qualified registry core environment is missing")?;
    let image = env
        .images
        .get("verify")
        .context("registry verifier image pin missing")?;
    let image_sha = StrictDependencyReadback::pinned_digest(image)
        .context("registry verifier image is not immutable")?;
    Ok(RegistryBuildProfile::new(LEAN_RELEASE, image_sha)?)
}

impl RegistryRuntime {
    pub fn load(
        config: &Config,
        pool: PgPool,
        environments: &Environments,
        policy: RegistryPolicy,
    ) -> anyhow::Result<Self> {
        ensure!(
            config.executor == "kube",
            "registry producer requires the pinned gVisor executor"
        );
        let build = build_profile(environments)?;
        let name = config.environments_dir.join("toolchain-v4.33.1.json");
        let meta = name.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= MAX_TOOLCHAIN_MANIFEST_BYTES,
            "registry installed toolchain manifest is not a bounded regular file"
        );
        let manifest = ToolchainManifest::from_canonical(&std::fs::read(&name)?)?;
        ensure!(
            manifest.release() == LEAN_RELEASE
                && manifest.distribution_sha256() == DISTRIBUTION_SHA256
                && manifest.platform().os == "linux"
                && manifest.platform().architecture == "amd64"
                && manifest.platform().variant.is_empty(),
            "registry installed toolchain identity differs from the pinned release"
        );
        let storage = RegistryStorage::new(config, pool.clone())?;
        ensure!(
            storage.store_id() == policy.store_sha256,
            "registry artifact provider differs from the qualified store pin"
        );
        let source_policy =
            CurrentSourcePolicy::new(policy.policy_sha256.clone(), policy.review_digests.clone())?;
        let pending = PendingPackageIndex::new(
            pool.clone(),
            storage.port.store_id().clone(),
            source_policy.clone(),
        )?;
        let public =
            PublicPackageIndex::new(pool.clone(), storage.port.store_id().clone(), source_policy)?;
        let reader = PublicPackageReader::new(pool.clone(), &policy)?;
        Ok(Self {
            policy,
            storage,
            toolchain: manifest,
            build,
            pending,
            public,
            reader,
            pool,
        })
    }
    pub fn profile(&self) -> RegistryProducerProfile<'_> {
        RegistryProducerProfile {
            toolchain: &self.toolchain,
            build: &self.build,
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub async fn store_verified_capture(
        &self,
        pool: &PgPool,
        input: CandidateInput,
        verification_id: Uuid,
        run_id: Uuid,
        att: &qed_core::attestation::Attestation,
        rule: &RegistrySourceRule,
        capture: &RegistryPackageCapture,
        work: &Path,
    ) -> anyhow::Result<()> {
        use qed_core::run::{RunResult, StepVerdict};
        ensure!(
            att.check_seal()
                && att.claim.result == RunResult::Pass
                && !att.claim.conditional
                && att.run.run_id == run_id.to_string(),
            "registry capture does not name a sealed passing ordinary run"
        );
        check_capture(rule, capture)?;
        let mut steps = att
            .steps
            .iter()
            .filter(|s| s.name == "capture:registry-package");
        let step = steps
            .next()
            .context("sealed package capture step missing")?;
        ensure!(
            steps.next().is_none()
                && !step.counts
                && step.verdict == StepVerdict::Ok
                && step
                    .outputs
                    .get("package_manifest_sha256")
                    .and_then(serde_json::Value::as_str)
                    == Some(capture.assembled.manifest_sha256.as_str())
                && step
                    .outputs
                    .get("lake_transport_sha256")
                    .and_then(serde_json::Value::as_str)
                    == Some(capture.transport_sha256.as_str())
                && step
                    .outputs
                    .get("coverage_sha256")
                    .and_then(serde_json::Value::as_str)
                    == Some(capture.coverage.sha256.as_str())
                && step
                    .outputs
                    .get("coverage_bytes")
                    .and_then(serde_json::Value::as_u64)
                    == Some(capture.coverage.bytes),
            "registry capture differs from the attestation seal"
        );
        let now_public:bool=sqlx::query_scalar("select exists(select 1 from verifications v join runs r on r.id=v.run_id and r.verification_id=v.id join candidates c on c.id=v.candidate_id and c.id=r.candidate_id join builds b on b.id=v.build_id and b.project_id=c.project_id join projects p on p.id=b.project_id where v.id=$1 and r.id=$2 and v.attestation_sha256=$3 and c.id=$4 and c.input_generation=$5 and v.visibility='public' and r.visibility='public' and c.visibility='public' and b.visibility='public' and p.visibility='public' and v.owner_id is null and r.owner_id is null and c.owner_id is null and p.owner_id is null and v.result='pass' and r.result='pass' and r.state='finished' and p.licence=$6 and not exists(select 1 from verification_batch_items i where i.candidate_id=c.id or i.job_id=r.job_id))")
            .bind(verification_id).bind(run_id).bind(&att.attestation_sha256).bind(input.id).bind(input.generation).bind(&rule.licence).fetch_one(pool).await?;
        ensure!(
            now_public,
            "registry source is no longer an eligible public verification"
        );
        let children = self
            .load_dependency_admissions(
                &capture.dependencies,
                &capture.toolchain_manifest,
                &capture.build_profile,
            )
            .await?;
        let raw_lock = if children.is_empty() {
            Vec::new()
        } else {
            capture.read_source_lock(work)?
        };
        let dependent = (!children.is_empty()).then_some(DependentAdmissionInput {
            raw_lock: &raw_lock,
            children: &children,
        });
        self.storage.store_capture(run_id, capture, work).await?;
        let license = match rule.licence.as_str() {
            "MIT" => RedistributionLicense::Mit,
            "Apache-2.0" => RedistributionLicense::Apache20,
            "BSD-2-Clause" => RedistributionLicense::Bsd2Clause,
            "BSD-3-Clause" => RedistributionLicense::Bsd3Clause,
            _ => anyhow::bail!("unsupported registry source licence"),
        };
        let raw_mapping = capture.read_mapping(work)?;
        let coverage = capture.read_coverage(work)?;
        self.pending
            .record(PendingCaptureInput {
                verification_id,
                attestation: att,
                version: &capture.assembled.manifest,
                source_tree: &capture.source_tree,
                toolchain_manifest: &capture.toolchain_manifest,
                build_profile: &capture.build_profile,
                transport: &capture.assembled.capture.transport,
                raw_mapping: &raw_mapping,
                coverage: &coverage,
                module_views: &capture.assembled.normalized_views,
                dependent,
                entitlement: PublicSourceEntitlement {
                    repository: &rule.repository,
                    commit: &rule.commit,
                    subdirectory: &rule.subdirectory,
                    source_tree_sha256: &capture.assembled.manifest.build.source_tree_sha256,
                    license,
                    policy_sha256: &self.policy.policy_sha256,
                    review_evidence_sha256: &rule.review_sha256()?,
                },
            })
            .await?;
        tracing::info!(verification=%verification_id, manifest=%capture.assembled.manifest_sha256, "immutable registry package capture pending signed admission");
        Ok(())
    }
    async fn read_public(
        &self,
        admission: &PublicPackageAdmission,
        artifact: PublicArtifact<'_>,
        expected: Option<&ArtifactDigest>,
    ) -> anyhow::Result<Vec<u8>> {
        self.read_public_exact(
            &admission.manifest_sha256,
            &admission.transport_sha256,
            artifact,
            expected,
        )
        .await
    }
    async fn read_public_exact(
        &self,
        manifest: &str,
        transport: &str,
        artifact: PublicArtifact<'_>,
        expected: Option<&ArtifactDigest>,
    ) -> anyhow::Result<Vec<u8>> {
        let version = self
            .reader
            .resolve(manifest, transport, artifact)
            .await?
            .context("the selected public registry artifact is no longer available")?;
        ensure!(
            version.key().scope() == Scope::Public,
            "public package selection has a non-public scope"
        );
        ensure!(
            expected.is_none_or(|digest| version.key().artifact() == digest),
            "logical dependency artifact selection differs from the package manifest"
        );
        Ok(read_verified_bytes(
            &self.storage.port,
            &version,
            MAX_SINGLE_PUT_BYTES,
            Duration::from_secs(30),
        )
        .await?)
    }

    /// Reacquire the exact retained child admission at capture and at publication.
    /// No source discovery or alternate verification is allowed on recovery. Manifest
    /// and lock bytes are read with current public selectors; coverage checks fence the
    /// exact selected verification even if the same bytes have another admission.
    async fn load_dependency_admissions(
        &self,
        lineage: &[RegistryDependencyEvidence],
        toolchain: &ToolchainManifest,
        profile: &RegistryBuildProfile,
    ) -> anyhow::Result<Vec<RegistryAdmissionDependency>> {
        ensure!(
            lineage.len() <= MAX_REGISTRY_CAPTURE_DEPENDENCIES,
            "dependent capture roster exceeds bound"
        );
        tokio::time::timeout(Duration::from_secs(120), async {
            let mut children = Vec::with_capacity(lineage.len());
            let expected_toolchain = toolchain.digest()?;
            let expected_profile = profile.digest()?;
            for evidence in lineage {
                let proof = public_project_log_evidence(
                    &self.pool,
                    &PublicProjectEvidenceRequest {
                        verification_id: evidence.verification_id,
                        attestation_sha256: &evidence.attestation_sha256,
                    },
                    &self.policy.log_key,
                )
                .await?
                .context("selected dependency signed proof unavailable")?;
                let inclusion = proof.inclusion();
                ensure!(
                    inclusion.target().seq == evidence.log_entry_seq
                        && inclusion.target().entry_sha256 == evidence.log_entry_sha256
                        && inclusion.target().attestation_sha256 == evidence.attestation_sha256
                        && inclusion.head().seq == evidence.signed_head_seq
                        && inclusion.head().head == evidence.signed_head_sha256
                        && inclusion.trusted_key_sha256() == evidence.signing_key_sha256,
                    "selected dependency signed inclusion changed"
                );
                let mut captures = proof
                    .attestation()
                    .steps
                    .iter()
                    .filter(|s| s.name == "capture:registry-package");
                let capture = captures
                    .next()
                    .context("dependency signed capture unavailable")?;
                ensure!(
                    captures.next().is_none()
                        && !capture.counts
                        && capture.verdict == qed_core::run::StepVerdict::Ok
                        && capture
                            .outputs
                            .get("package_manifest_sha256")
                            .and_then(serde_json::Value::as_str)
                            == Some(&evidence.manifest_sha256)
                        && capture
                            .outputs
                            .get("lake_transport_sha256")
                            .and_then(serde_json::Value::as_str)
                            == Some(&evidence.transport_sha256),
                    "dependency signed capture differs"
                );
                let coverage = ArtifactDigest::new(
                    capture
                        .outputs
                        .get("coverage_sha256")
                        .and_then(serde_json::Value::as_str)
                        .context("dependency coverage digest missing")?
                        .into(),
                    capture
                        .outputs
                        .get("coverage_bytes")
                        .and_then(serde_json::Value::as_u64)
                        .context("dependency coverage length missing")?,
                )?;
                let selector = PublicArtifact::Coverage {
                    verification_id: evidence.verification_id,
                    attestation_sha256: &evidence.attestation_sha256,
                };
                let current =
                    |v: Option<qed_core::package::artifacts::allocated::AllocationVersion>| {
                        v.is_some_and(|v| {
                            v.key().scope() == Scope::Public && v.key().artifact() == &coverage
                        })
                    };
                ensure!(
                    current(
                        self.reader
                            .resolve(
                                &evidence.manifest_sha256,
                                &evidence.transport_sha256,
                                selector
                            )
                            .await?
                    ),
                    "exact dependency admission no longer current"
                );
                let version = PackageVersion::from_canonical(
                    &self
                        .read_public_exact(
                            &evidence.manifest_sha256,
                            &evidence.transport_sha256,
                            PublicArtifact::Manifest,
                            None,
                        )
                        .await?,
                )?;
                ensure!(
                    version.digest()? == evidence.manifest_sha256
                        && version.build_key == evidence.build_key
                        && version.build.build_profile_sha256 == expected_profile
                        && version.build.toolchain_manifest_sha256 == expected_toolchain,
                    "dependency descriptor differs from current profile"
                );
                let lock = version
                    .files
                    .iter()
                    .find(|f| f.path == "lake-manifest.json" && f.role == ArtifactRole::Source)
                    .context("dependency source lock missing")?;
                ensure!(lock.size <= 1 << 20, "dependency lock exceeds bound");
                let raw_lock = self
                    .read_public_exact(
                        &evidence.manifest_sha256,
                        &evidence.transport_sha256,
                        PublicArtifact::File("lake-manifest.json"),
                        Some(&ArtifactDigest::new(lock.sha256.clone(), lock.size)?),
                    )
                    .await?;
                ensure!(
                    current(
                        self.reader
                            .resolve(
                                &evidence.manifest_sha256,
                                &evidence.transport_sha256,
                                selector
                            )
                            .await?
                    ),
                    "selected dependency admission changed during readback"
                );
                children.push(RegistryAdmissionDependency {
                    evidence: evidence.clone(),
                    proof,
                    version,
                    raw_lock,
                });
            }
            Ok(children)
        })
        .await?
    }

    async fn publish_one(&self, pool: &PgPool, key: &PendingCaptureKey) -> anyhow::Result<()> {
        let Some(capture) = self.pending.fetch(key).await? else {
            return Ok(());
        };
        if capture.state != PendingCaptureState::ReadyForSignedCheck {
            return Ok(());
        }
        let evidence = public_project_log_evidence(
            pool,
            &PublicProjectEvidenceRequest {
                verification_id: key.verification_id,
                attestation_sha256: &key.attestation_sha256,
            },
            &self.policy.log_key,
        )
        .await?
        .context("exact signed public package evidence unavailable")?;
        let version = PackageVersion::from_canonical(
            &self
                .storage
                .read_pending(&capture, &PendingObject::Manifest)
                .await?,
        )?;
        let raw_mapping = self
            .storage
            .read_pending(&capture, &PendingObject::Mapping)
            .await?;
        let mapping = LakeMapping::parse(&raw_mapping)?;
        let transport = LakeTransport::from_canonical(
            &self
                .storage
                .read_pending(&capture, &PendingObject::Transport)
                .await?,
            capture.manifest_sha256(),
            &mapping,
        )?;
        let source_tree = SourceTree::from_canonical(
            &self
                .storage
                .read_pending(&capture, &PendingObject::SourceTree)
                .await?,
        )?;
        let toolchain_manifest = ToolchainManifest::from_canonical(
            &self
                .storage
                .read_pending(&capture, &PendingObject::ToolchainManifest)
                .await?,
        )?;
        let build_profile = RegistryBuildProfile::from_canonical(
            &self
                .storage
                .read_pending(&capture, &PendingObject::BuildProfile)
                .await?,
        )?;
        let coverage = self
            .storage
            .read_pending(&capture, &PendingObject::Coverage)
            .await?;
        let mut module_views = BTreeMap::new();
        for module in &version.modules {
            let name = &module.identity.module;
            module_views.insert(
                name.clone(),
                self.storage
                    .read_pending(&capture, &PendingObject::ModuleView(name.clone()))
                    .await?,
            );
        }
        let lineage = capture
            .dependencies()
            .context("pending exact dependency roster missing")?;
        let children = self
            .load_dependency_admissions(lineage, &toolchain_manifest, &build_profile)
            .await?;
        let raw_lock = if children.is_empty() {
            Vec::new()
        } else {
            self.storage
                .read_pending(&capture, &PendingObject::File("lake-manifest.json".into()))
                .await?
        };
        let dependent = (!children.is_empty()).then_some(DependentAdmissionInput {
            raw_lock: &raw_lock,
            children: &children,
        });
        let admission = self
            .public
            .admit(AdmissionInput {
                evidence: &evidence,
                version: &version,
                source_tree: &source_tree,
                toolchain_manifest: &toolchain_manifest,
                build_profile: &build_profile,
                transport: &transport,
                raw_mapping: &raw_mapping,
                coverage: &coverage,
                module_views: &module_views,
                dependent,
                entitlement: capture
                    .entitlement()
                    .context("pending source entitlement no longer current")?,
            })
            .await?;
        tracing::info!(verification=%admission.verification_id, manifest=%admission.manifest_sha256, transport=%admission.transport_sha256, head=admission.signed_head_seq, "signed public registry package admitted");
        Ok(())
    }
    pub async fn select(
        &self,
        pool: &PgPool,
        input: CandidateInput,
        spec: &ProjectSpec,
        env: &Environment,
    ) -> anyhow::Result<Option<&RegistrySourceRule>> {
        if env.id != "v4.33.1-core" {
            return Ok(None);
        };
        let Some(rule) = self
            .policy
            .sources
            .iter()
            .find(|r| r.matches(&spec.repo, &spec.commit, spec.path.as_deref()))
        else {
            return Ok(None);
        };
        let public:bool=sqlx::query_scalar("select exists(select 1 from candidates c join projects p on p.id=c.project_id where c.id=$1 and c.input_generation=$2 and c.kind='build' and c.visibility='public' and c.owner_id is null and p.visibility='public' and p.owner_id is null and c.source_id not in ('native','verification-requests') and p.licence=$3 and not exists(select 1 from verification_batch_items i where i.candidate_id=c.id))")
            .bind(input.id).bind(input.generation).bind(&rule.licence).fetch_one(pool).await?;
        Ok(public.then_some(rule))
    }
}

// Each exact public dependency is independently admitted and selected, then all loaded
// modules are replayed normally. Failure in resolution or staging falls back. Admission
// of the consuming package is a separate noncounting capture and signed publication.
#[async_trait::async_trait]
impl RegistryDependencyResolver for RegistryRuntime {
    async fn resolve_one(
        &self,
        pin: &LakeGitPin,
        profile: RegistryProducerProfile<'_>,
        work: &Path,
        budget: RegistryDependencyBudget,
    ) -> anyhow::Result<RegistryDependencySelection> {
        self.resolve_dependency(pin, profile, work, budget).await
    }

    async fn confirm_one(
        &self,
        pin: &LakeGitPin,
        profile: RegistryProducerProfile<'_>,
        evidence: &RegistryDependencyEvidence,
    ) -> anyhow::Result<()> {
        let admission = self.exact_dependency_admission(pin, profile).await?;
        ensure!(
            dependency_evidence(pin, &admission) == *evidence,
            "dependency admission changed during closure resolution"
        );
        self.confirm_public_coverage(&admission).await
    }
}

impl RegistryRuntime {
    async fn exact_dependency_admission(
        &self,
        pin: &LakeGitPin,
        profile: RegistryProducerProfile<'_>,
    ) -> anyhow::Result<PublicPackageAdmission> {
        let discovery = self
            .reader
            .discover_source_with_profile(
                &pin.repository,
                &pin.commit,
                &pin.subdirectory,
                &profile.toolchain.digest()?,
                Some(&profile.build.digest()?),
                2,
            )
            .await?;
        ensure!(
            !discovery.is_ambiguous(),
            "the exact registry dependency has multiple signed admissions"
        );
        discovery
            .admissions
            .into_iter()
            .next()
            .context("the exact registry dependency is not admitted")
    }
    async fn confirm_public_coverage(
        &self,
        admission: &PublicPackageAdmission,
    ) -> anyhow::Result<()> {
        ensure!(
            self.reader
                .resolve(
                    &admission.manifest_sha256,
                    &admission.transport_sha256,
                    PublicArtifact::Coverage {
                        verification_id: admission.verification_id,
                        attestation_sha256: &admission.attestation_sha256,
                    }
                )
                .await?
                .is_some(),
            "dependency admission changed during staging"
        );
        Ok(())
    }
    async fn resolve_dependency(
        &self,
        pin: &LakeGitPin,
        profile: RegistryProducerProfile<'_>,
        work: &Path,
        budget: RegistryDependencyBudget,
    ) -> anyhow::Result<RegistryDependencySelection> {
        let tc = profile.toolchain.digest()?;
        let admission = self.exact_dependency_admission(pin, profile).await?;
        let signed = public_project_log_evidence(
            &self.pool,
            &PublicProjectEvidenceRequest {
                verification_id: admission.verification_id,
                attestation_sha256: &admission.attestation_sha256,
            },
            &self.policy.log_key,
        )
        .await?
        .context("the exact dependency has no current signed evidence")?;
        let inclusion = signed.inclusion();
        ensure!(
            inclusion.target().seq == admission.log_entry_seq
                && inclusion.target().entry_sha256 == admission.log_entry_sha256
                && inclusion.target().attestation_sha256 == admission.attestation_sha256
                && inclusion.trusted_key_sha256() == admission.signing_key_sha256
                && inclusion.head().seq == admission.signed_head_seq
                && inclusion.head().head == admission.signed_head_sha256,
            "the selected dependency admission differs from its independently checked inclusion"
        );
        let att = signed.attestation();
        let mut captures = att
            .steps
            .iter()
            .filter(|s| s.name == "capture:registry-package");
        let capture = captures
            .next()
            .context("signed dependency capture step missing")?;
        ensure!(
            captures.next().is_none()
                && !capture.counts
                && capture.verdict == qed_core::run::StepVerdict::Ok
                && capture
                    .outputs
                    .get("package_manifest_sha256")
                    .and_then(serde_json::Value::as_str)
                    == Some(&admission.manifest_sha256)
                && capture
                    .outputs
                    .get("lake_transport_sha256")
                    .and_then(serde_json::Value::as_str)
                    == Some(&admission.transport_sha256)
                && capture
                    .outputs
                    .get("coverage_sha256")
                    .and_then(serde_json::Value::as_str)
                    == Some(&admission.coverage_sha256),
            "selected package does not match the signed dependency capture"
        );
        let manifest = PackageVersion::from_canonical(
            &self
                .read_public(&admission, PublicArtifact::Manifest, None)
                .await?,
        )?;
        ensure!(
            manifest.digest()? == admission.manifest_sha256
                && manifest.build_key == admission.build_key
                && manifest.build.repository == pin.repository
                && manifest.build.package == pin.name
                && manifest.build.commit == pin.commit
                && manifest.build.subdirectory == pin.subdirectory
                && manifest.build.toolchain_manifest_sha256 == tc
                && manifest.build.build_profile_sha256 == profile.build.digest()?,
            "the selected dependency differs from its exact source and environment"
        );
        let mut builds = att
            .steps
            .iter()
            .filter(|s| s.name == "build:registry-project");
        let build = builds
            .next()
            .context("signed dependency build step missing")?;
        let lock = manifest
            .files
            .iter()
            .find(|f| f.path == "lake-manifest.json")
            .context("selected dependency source lock missing")?;
        ensure!(
            builds.next().is_none()
                && build.kind == qed_core::run::StepKind::Build
                && build.counts
                && build.verdict == qed_core::run::StepVerdict::Ok
                && build.exit_code == Some(0)
                && build.signal.is_none()
                && build
                    .outputs
                    .get("registry_build_key")
                    .and_then(serde_json::Value::as_str)
                    == Some(&manifest.build_key)
                && lock.role == ArtifactRole::Source
                && lock.size <= 1 << 20
                && build
                    .outputs
                    .get("registry_source_lock_sha256")
                    .and_then(serde_json::Value::as_str)
                    == Some(&lock.sha256),
            "selected dependency differs from its signed build and source lock"
        );
        let dependencies = match build.outputs.get("registry_dependencies") {
            Some(serde_json::Value::Array(list))
                if list.len() <= MAX_REGISTRY_CAPTURE_DEPENDENCIES =>
            {
                serde_json::from_value::<Vec<RegistryDependencyEvidence>>(
                    serde_json::Value::Array(list.clone()),
                )?
            }
            // Previously admitted v2 leaves precede the flattened lineage contract.
            None if manifest.build.dependency_edges.is_empty() => Vec::new(),
            _ => anyhow::bail!("selected dependency lacks a bounded committed lineage"),
        };
        let source_tree = SourceTree::from_canonical(
            &self
                .read_public(&admission, PublicArtifact::SourceTree, None)
                .await?,
        )?;
        let raw_mapping = self
            .read_public(&admission, PublicArtifact::Mapping, None)
            .await?;
        let mapping = LakeMapping::parse(&raw_mapping)?;
        let transport = LakeTransport::from_canonical(
            &self
                .read_public(&admission, PublicArtifact::Transport, None)
                .await?,
            &admission.manifest_sha256,
            &mapping,
        )?;
        ensure!(
            transport.digest(&admission.manifest_sha256, &mapping)? == admission.transport_sha256,
            "dependency transport differs from signed admission"
        );
        // Check the remaining closure budget before allocating a spool or fetching payloads.
        budget.reserve(&manifest, &transport)?;
        // Each input was selected by its logical role and current signed admission.
        // Freeze exact bytes outside the run tree. Do not mount this spool into a job.
        let mut roster = BTreeMap::new();
        for file in &manifest.files {
            let digest = ArtifactDigest::new(file.sha256.clone(), file.size)?;
            if let Some((old, _)) = roster.insert(
                file.sha256.clone(),
                (digest.clone(), PublicArtifact::File(&file.path)),
            ) {
                ensure!(
                    old == digest,
                    "same dependency digest has inconsistent length"
                );
            }
        }
        for archive in &transport.archives {
            let digest = ArtifactDigest::new(archive.sha256.clone(), archive.bytes)?;
            if let Some((old, _)) = roster.insert(
                archive.sha256.clone(),
                (
                    digest.clone(),
                    PublicArtifact::Archive {
                        input_hash: &archive.input_hash,
                        lake_hash: &archive.lake_hash,
                    },
                ),
            ) {
                ensure!(
                    old == digest,
                    "same dependency digest has inconsistent length"
                );
            }
        }
        let parent = work.parent().context("run work parent missing")?;
        let artifacts = tempfile::Builder::new()
            .prefix("registry-delivery-")
            .tempdir_in(parent)?;
        for (expected, selector) in roster.into_values() {
            let bytes = self
                .read_public(&admission, selector, Some(&expected))
                .await?;
            ensure!(
                bytes.len() as u64 == expected.bytes()
                    && qed_core::sha256_hex(&bytes) == expected.sha256(),
                "logical dependency artifact differs from its package manifest"
            );
            use tokio::io::AsyncWriteExt;
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(artifacts.path().join(expected.sha256()))
                .await?;
            file.write_all(&bytes).await?;
            file.flush().await?;
        }
        // Do not reuse permission after a visibility or policy change during delivery.
        self.confirm_public_coverage(&admission).await?;
        let raw_lock = tokio::fs::read(artifacts.path().join(&lock.sha256)).await?;
        let source_pins = LakeSourcePins::parse(&raw_lock)?;
        ensure!(
            source_pins.sha256() == lock.sha256 && source_pins.bytes() == lock.size,
            "dependency source lock differs from selected manifest"
        );
        let evidence = dependency_evidence(pin, &admission);
        Ok(RegistryDependencySelection {
            evidence,
            manifest,
            source_pins,
            dependencies,
            source_tree,
            transport,
            raw_mapping,
            artifacts,
        })
    }
}

fn dependency_evidence(
    pin: &LakeGitPin,
    admission: &PublicPackageAdmission,
) -> RegistryDependencyEvidence {
    RegistryDependencyEvidence {
        pin: pin.clone(),
        build_key: admission.build_key.clone(),
        manifest_sha256: admission.manifest_sha256.clone(),
        transport_sha256: admission.transport_sha256.clone(),
        verification_id: admission.verification_id,
        attestation_sha256: admission.attestation_sha256.clone(),
        log_entry_seq: admission.log_entry_seq,
        log_entry_sha256: admission.log_entry_sha256.clone(),
        signed_head_seq: admission.signed_head_seq,
        signed_head_sha256: admission.signed_head_sha256.clone(),
        signing_key_sha256: admission.signing_key_sha256.clone(),
    }
}

// Publication must not delay job lease renewal, log signing, or other housekeeping.
pub async fn publication_loop(
    app: std::sync::Arc<crate::app::App>,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    let Some(runtime) = &app.registry_packages else {
        return;
    };
    let mut interval = tokio::time::interval(Duration::from_secs(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut cursor: Option<PendingCaptureKey> = None;
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            _ = interval.tick() => {}
        }
        if *stop.borrow() {
            break;
        }
        match runtime.pending.ready_after(4, cursor.as_ref()).await {
            Ok(keys) if keys.is_empty() => cursor = None,
            Ok(keys) => {
                for key in keys {
                    // A stop starts no publication more; the one under way ends first.
                    if *stop.borrow() {
                        return;
                    }
                    let result = tokio::time::timeout(
                        Duration::from_secs(180),
                        runtime.publish_one(&app.pool, &key),
                    )
                    .await;
                    match result {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            tracing::warn!(verification=%key.verification_id, %error, "registry package publication held")
                        }
                        Err(_) => {
                            tracing::warn!(verification=%key.verification_id, "registry package publication timed out")
                        }
                    }
                    cursor = Some(key);
                }
            }
            Err(error) => tracing::warn!(%error, "registry pending publication query failed"),
        }
    }
}
