//! Trusted public registry producer and immutable artifact storage adapters.
//!
//! Only the operator's exact source and storage policies enable capture. Until
//! signed package admission completes, a captured byte has no delivery URL.

use crate::config::{Blobs, Config, Environments};
use anyhow::{Context as _, ensure};
use futures::{StreamExt, TryStreamExt};
use qed_core::{
    db::{package_artifacts::PgAllocationRecords, registry::CandidateInput},
    package::{
        RegistryBuildProfile, RegistryPolicy, RegistrySourceRule, Scope, SourceTreeEntry,
        ToolchainManifest,
        artifacts::{
            ArtifactDigest, ArtifactStream,
            allocated::{
                AllocationPort, Allocations, WriterFence,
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
    pipeline::{RegistryPackageCapture, RegistryProducerProfile},
    registry_artifacts::RegistryArtifact,
    spec::ProjectSpec,
    telemetry::StrictDependencyReadback,
};
use sqlx::PgPool;
use std::{path::Path, time::Duration};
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
        let build = RegistryBuildProfile::new(LEAN_RELEASE, image_sha)?;
        let storage = RegistryStorage::new(config, pool)?;
        ensure!(
            storage.store_id() == policy.store_sha256,
            "registry artifact provider differs from the qualified store pin"
        );
        Ok(Self {
            policy,
            storage,
            toolchain: manifest,
            build,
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
        self.storage.store_capture(run_id, capture, work).await?;
        tracing::info!(verification=%verification_id, manifest=%capture.assembled.manifest_sha256, "immutable registry package bytes selected; awaiting signed admission");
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
