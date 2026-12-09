//! Registry producer entry into the ordinary project verification pipeline.
//!
//! This first profile builds dependency-free repositories, and requires exact run
//! isolation. The resolver supplies the selected source/build identities. This
//! path is not selected by the worker until package artifact admission is wired.

use super::{Context, Executor, Outcome, ProjectSpec};
use crate::{
    local::Command,
    registry_build::{RegistryBuildPlan, RegistryBuildSpec},
    telemetry::StrictDependencyReadback,
};
use anyhow::ensure;
use async_trait::async_trait;
use qed_core::{
    attestation::ProjectSubject,
    package::{
        BuildInputs, ClosurePlan, ClosureRequest, DependencyEdge, LakeGitPin, LakeSourcePins,
        LakeTransport, PACKAGE_BUILD_SCHEMA, PackageVersion, REGISTRY_LAYOUT_V1,
        RegistryBuildProfile, Scope, SelectedPackage, SourceTree, ToolchainManifest,
        ToolchainSelection, resolve_closure,
    },
    project::RepoId,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

/// The independently provisioned immutable build environment. Selection is a
/// trusted worker policy, never part of the submitted verification spec.
#[derive(Clone, Copy)]
pub struct RegistryProducerProfile<'a> {
    pub toolchain: &'a ToolchainManifest,
    pub build: &'a RegistryBuildProfile,
}

/// A separately admitted dependency from the trusted registry reader. The producer
/// never accepts these coordinates from a project or from a cache hit alone.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RegistryDependencyEvidence {
    pub manifest_sha256: String,
    pub transport_sha256: String,
    pub verification_id: uuid::Uuid,
    pub attestation_sha256: String,
    pub signed_head_seq: u64,
    pub signed_head_sha256: String,
}
pub struct RegistryDependencySelection {
    pub evidence: RegistryDependencyEvidence,
    pub manifest: PackageVersion,
    pub source_tree: SourceTree,
    pub transport: LakeTransport,
    pub raw_mapping: Vec<u8>,
    /// Frozen, run-private SHA-addressed files; the stager independently checks every byte.
    pub artifacts: tempfile::TempDir,
}

#[async_trait]
pub trait RegistryDependencyResolver: Send + Sync {
    async fn resolve_one(
        &self,
        pin: &LakeGitPin,
        profile: RegistryProducerProfile<'_>,
        work: &Path,
    ) -> anyhow::Result<RegistryDependencySelection>;
}

#[derive(Clone, Copy)]
pub(super) struct RegistryProducerRequest<'a> {
    pub profile: RegistryProducerProfile<'a>,
    pub active: &'a AtomicBool,
    pub resolver: &'a dyn RegistryDependencyResolver,
}

pub(super) struct PreparedRegistryProducer {
    toolchain: ToolchainManifest,
    build: RegistryBuildProfile,
    inputs: BuildInputs,
    source: SourceTree,
    closure: ClosurePlan,
    pub plan: RegistryBuildPlan,
    pub dependency: Option<RegistryDependencyEvidence>,
}

impl PreparedRegistryProducer {
    pub fn dependency_libs(&self, work: &Path) -> Vec<PathBuf> {
        self.dependency
            .iter()
            .map(|d| {
                work.join("dependencies")
                    .join(&d.manifest_sha256)
                    .join(".lake/build/lib/lean")
            })
            .collect()
    }
    pub fn spec<'b>(&'b self, ctx: &'b Context<'b>) -> RegistryBuildSpec<'b> {
        RegistryBuildSpec {
            work: &ctx.work,
            toolchain: &ctx.env.toolchain_dir,
            toolchain_manifest: &self.toolchain,
            build_profile: &self.build,
            inputs: &self.inputs,
            source_tree: &self.source,
            closure: &self.closure,
            selected_packages: &[],
            timeout: Duration::from_secs(ctx.env.step_timeout_secs),
        }
    }
}

/// Check independently selected environment before any fetch or build. An
/// unsupported repository falls back to the unmodified ordinary pipeline.
pub(super) fn validate_entry(
    ctx: &Context<'_>,
    spec: &ProjectSpec,
    profile: RegistryProducerProfile<'_>,
) -> anyhow::Result<()> {
    super::dependency_capture::validate_core_env(ctx.env)?;
    ensure!(
        spec.repo.starts_with("https://")
            && RepoId::parse(&spec.repo).is_ok()
            && spec.commit.len() == 40
            && spec
                .commit
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && spec.comparators.is_empty(),
        "a registry producer requires an exact repository commit and no comparator"
    );
    ensure!(
        profile.toolchain.release() == ctx.env.toolchain
            && profile.build.release() == ctx.env.toolchain
            && ctx.env.lean_path.is_empty()
            && ctx.env.packages.is_empty()
            && ctx.env.packages_dir.is_none(),
        "the registry producer requires a core-only verification environment"
    );
    let image = ctx.executor.image();
    ensure!(
        ctx.executor.sandbox() == "job:gvisor-qed"
            && ctx.env.images.get("verify") == Some(&image)
            && StrictDependencyReadback::pinned_digest(&image)
                == Some(profile.build.verifier_image_sha256()),
        "the registry producer requires the selected immutable gVisor executor image"
    );
    Ok(())
}

/// From the exact observed repository checkout, derive the immutable package
/// build and prepare a separate private source copy. If qualification fails,
/// nothing in the ordinary checkout was changed.
pub(super) async fn prepare(
    ctx: &Context<'_>,
    subject: &ProjectSubject,
    fetched: &Path,
    project: &Path,
    profile: RegistryProducerProfile<'_>,
    resolver: &dyn RegistryDependencyResolver,
) -> anyhow::Result<PreparedRegistryProducer> {
    let lock = crate::package_build::file_bytes(&project.join("lake-manifest.json"))?;
    let pins = LakeSourcePins::parse(&lock)?;
    ensure!(
        pins.sha256() == subject.manifest_sha256,
        "the registry source lock differs from the fetched project"
    );
    let dependency = match pins.pins() {
        [] => None,
        [pin] if !pin.inherited => Some(resolver.resolve_one(pin, profile, &ctx.work).await?),
        _ => anyhow::bail!(
            "the current registry consumer profile supports one direct, dependency-free package"
        ),
    };

    let work = ctx.work.clone();
    let toolchain = ctx.env.toolchain_dir.clone();
    let timeout = Duration::from_secs(ctx.env.step_timeout_secs);
    let selected_toolchain = profile.toolchain.clone();
    let selected_build = profile.build.clone();
    let subject = subject.clone();
    let fetched = fetched.to_owned();
    let project = project.to_owned();
    tokio::task::spawn_blocking(move || {
        let profile = RegistryProducerProfile {
            toolchain: &selected_toolchain,
            build: &selected_build,
        };
        let fetched = fetched.as_path();
        let project = project.as_path();
        crate::package_build::directory(&work)?;
        crate::package_build::directory(fetched)?;
        crate::package_build::directory(project)?;
        ensure!(
            fetched.starts_with(&work) && project.starts_with(fetched),
            "fetched project is outside its run"
        );
        let lock = crate::package_build::file_bytes(&project.join("lake-manifest.json"))?;
        ensure!(
            LakeSourcePins::parse(&lock)? == pins,
            "the source lock changed after registry resolution"
        );
        let selected = dependency
            .as_ref()
            .map(|d| -> anyhow::Result<_> {
                let pin = &pins.pins()[0];
                let build = &d.manifest.build;
                ensure!(
                    d.manifest.digest()? == d.evidence.manifest_sha256
                        && build.package == pin.name
                        && build.repository == pin.repository
                        && build.commit == pin.commit
                        && build.subdirectory == pin.subdirectory
                        && build.dependency_edges.is_empty()
                        && build.toolchain_manifest_sha256 == profile.toolchain.digest()?
                        && build.build_profile_sha256 == profile.build.digest()?,
                    "resolved dependency differs from exact source lock and build profile"
                );
                Ok(SelectedPackage {
                    manifest_sha256: &d.evidence.manifest_sha256,
                    scoped_build: build.scoped(Scope::Public)?,
                    manifest: &d.manifest,
                    authorized_for: Scope::Public,
                    admitted_and_redistributable: true,
                })
            })
            .transpose()?
            .into_iter()
            .collect::<Vec<_>>();
        let edges = selected
            .iter()
            .map(|d| DependencyEdge {
                name: d.manifest.build.package.clone(),
                build_key: d.manifest.build_key.clone(),
                manifest_sha256: d.manifest_sha256.to_owned(),
                role: "lean".into(),
                options: BTreeMap::new(),
            })
            .collect::<Vec<_>>();
        // Only the repository checkout's own Git metadata is left out.
        let source = crate::source_inventory::capture_checkout_source(project, project == fetched)?;
        let inputs = BuildInputs {
            schema: PACKAGE_BUILD_SCHEMA.into(),
            package: pins.package().into(),
            repository: RepoId::parse(&subject.repo)?.key().into(),
            commit: subject.commit.clone(),
            subdirectory: subject.path.clone().unwrap_or_default(),
            source_tree_sha256: source.digest()?,
            toolchain_manifest_sha256: profile.toolchain.digest()?,
            platform: profile.toolchain.platform().clone(),
            build_profile_sha256: profile.build.digest()?,
            dependency_edges: edges.clone(),
            declared_inputs: vec![],
        };
        inputs.key()?;
        let request = ClosureRequest {
            scope: Scope::Public,
            toolchain_manifest_sha256: inputs.toolchain_manifest_sha256.clone(),
            build_profile_sha256: inputs.build_profile_sha256.clone(),
            platform: inputs.platform.clone(),
            layout_version: REGISTRY_LAYOUT_V1.into(),
            dependencies: edges,
        };
        let roots = profile
            .toolchain
            .roots()
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let closure = resolve_closure(
            &request,
            &ToolchainSelection {
                manifest_sha256: &request.toolchain_manifest_sha256,
                platform: &request.platform,
                roots: &roots,
                modules: profile.toolchain.modules(),
                authorized_for: Scope::Public,
                qualified: true,
            },
            &selected,
        )?;
        crate::source_inventory::copy_selected_source(project, &work.join("source"), &source)?;
        for directory in ["dependencies", "lake-cache", "control", "home", "tmp"] {
            std::fs::create_dir(work.join(directory))?;
        }
        if let Some(d) = &dependency {
            let artifact_source =
                crate::registry_delivery::FrozenArtifactDirectory::new(d.artifacts.path())?;
            crate::registry_delivery::stage(
                &work,
                &[crate::registry_delivery::SelectedDelivery {
                    manifest_sha256: &d.evidence.manifest_sha256,
                    manifest: &d.manifest,
                    source_tree: &d.source_tree,
                    transport_sha256: &d.evidence.transport_sha256,
                    transport: &d.transport,
                    raw_mapping: &d.raw_mapping,
                }],
                &artifact_source,
            )?;
        }
        let manifests = selected.iter().map(|d| d.manifest).collect::<Vec<_>>();
        let plan = RegistryBuildPlan::prepare(RegistryBuildSpec {
            work: &work,
            toolchain: &toolchain,
            toolchain_manifest: profile.toolchain,
            build_profile: profile.build,
            inputs: &inputs,
            source_tree: &source,
            closure: &closure,
            selected_packages: &manifests,
            timeout,
        })?;
        let dependency = dependency.map(|d| d.evidence);
        Ok(PreparedRegistryProducer {
            toolchain: selected_toolchain,
            build: selected_build,
            inputs,
            source,
            closure,
            plan,
            dependency,
        })
    })
    .await?
}

/// Apply strict terminal readback to every offline command in this project run,
/// including export and every kernel. No selection can weaken an ordinary verdict.
pub(super) struct RegistryExecutor<'a> {
    pub inner: &'a dyn Executor,
    pub image: &'a str,
    pub active: &'a AtomicBool,
}

#[async_trait]
impl Executor for RegistryExecutor<'_> {
    async fn run(
        &self,
        mut cmd: Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<Outcome> {
        let offline = self.active.load(Ordering::Acquire) && !cmd.network;
        if offline {
            cmd.strict_dependency_readback = true;
        }
        let outcome = self.inner.run(cmd, log).await?;
        if offline {
            ensure!(
                outcome
                    .kubernetes_pod_timing
                    .as_ref()
                    .and_then(|p| p.strict_dependency_readback.as_ref())
                    .is_some_and(|r| r.matches(self.image, outcome.exit_code, outcome.signal)),
                "registry step has no matching strict terminal execution evidence"
            );
        }
        Ok(outcome)
    }
    async fn finish(&self, work: &Path) {
        self.inner.finish(work).await;
    }
    fn steps_at_once(&self) -> usize {
        self.inner.steps_at_once()
    }
    fn minimum_step_timeout(&self) -> Duration {
        self.inner.minimum_step_timeout()
    }
    fn sandbox(&self) -> String {
        self.inner.sandbox()
    }
    fn image(&self) -> String {
        self.inner.image()
    }
    fn host(&self) -> String {
        self.inner.host()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::KubernetesPodTiming;
    use std::sync::Mutex;

    fn root(temp: &tempfile::TempDir) -> std::path::PathBuf {
        temp.path().canonicalize().unwrap()
    }

    #[test]
    fn root_and_nested_checkouts_stage_only_the_selected_source() {
        let temp = tempfile::tempdir().unwrap();
        let work = root(&temp);
        let fetched = work.join("fetch-tmp/src");
        std::fs::create_dir_all(fetched.join(".git")).unwrap();
        std::fs::write(fetched.join(".git/HEAD"), b"git metadata").unwrap();
        std::fs::write(
            fetched.join("Main.lean"),
            b"theorem here : True := True.intro\n",
        )
        .unwrap();
        let tree = crate::source_inventory::capture_checkout_source(&fetched, true).unwrap();
        crate::source_inventory::copy_selected_source(&fetched, &work.join("source"), &tree)
            .unwrap();
        assert_eq!(
            std::fs::read(work.join("source/Main.lean")).unwrap(),
            b"theorem here : True := True.intro\n"
        );
        assert!(!work.join("source/.git").exists());
        assert!(fetched.join(".git/HEAD").is_file());
        assert!(fetched.join("Main.lean").is_file());

        let temp = tempfile::tempdir().unwrap();
        let work = root(&temp);
        let fetched = work.join("fetch-tmp/src");
        std::fs::create_dir_all(fetched.join(".git")).unwrap();
        let nested = fetched.join("lean");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(nested.join("Main.lean"), b"source").unwrap();
        std::fs::write(fetched.join("other.txt"), b"not selected").unwrap();
        let tree = crate::source_inventory::capture_checkout_source(&nested, false).unwrap();
        crate::source_inventory::copy_selected_source(&nested, &work.join("source"), &tree)
            .unwrap();
        assert_eq!(
            std::fs::read(work.join("source/Main.lean")).unwrap(),
            b"source"
        );
        assert!(!work.join("source/other.txt").exists());
        assert!(fetched.join(".git").is_dir());
        assert!(nested.join("Main.lean").is_file());
        assert!(
            crate::source_inventory::copy_selected_source(&nested, &work.join("source"), &tree)
                .is_err()
        );
    }

    struct FakeExecutor {
        image: String,
        provide_readback: bool,
        calls: Mutex<Vec<(bool, bool)>>,
    }
    #[async_trait]
    impl Executor for FakeExecutor {
        async fn run(
            &self,
            cmd: Command,
            _log: tokio::sync::mpsc::Sender<Vec<u8>>,
        ) -> anyhow::Result<Outcome> {
            self.calls
                .lock()
                .unwrap()
                .push((cmd.network, cmd.strict_dependency_readback));
            Ok(Outcome {
                exit_code: Some(0),
                kubernetes_pod_timing: self.provide_readback.then(|| KubernetesPodTiming {
                    strict_dependency_readback: Some(StrictDependencyReadback {
                        schema: StrictDependencyReadback::SCHEMA.into(),
                        submitted_job_spec_sha256: "a".repeat(64),
                        admitted_job_spec_sha256: "a".repeat(64),
                        final_job_spec_sha256: "a".repeat(64),
                        pod_spec_sha256: "b".repeat(64),
                        pod_labels_sha256: "b".repeat(64),
                        job_uid_sha256: "c".repeat(64),
                        pod_uid_sha256: "d".repeat(64),
                        terminal_status_sha256: "e".repeat(64),
                        image: self.image.clone(),
                        image_id: self.image.clone(),
                        exit_code: Some(0),
                        signal: None,
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            })
        }
        fn sandbox(&self) -> String {
            "job:gvisor-qed".into()
        }
        fn image(&self) -> String {
            self.image.clone()
        }
        fn host(&self) -> String {
            "fixture".into()
        }
    }

    #[tokio::test]
    async fn registry_executor_requires_actual_terminal_readback_for_offline_steps() {
        let image = format!("ghcr.io/stubbi/qed-verify@sha256:{}", "a".repeat(64));
        for provide_readback in [false, true] {
            let inner = FakeExecutor {
                image: image.clone(),
                provide_readback,
                calls: Mutex::new(vec![]),
            };
            let active = AtomicBool::new(false);
            let strict = RegistryExecutor {
                inner: &inner,
                image: &image,
                active: &active,
            };
            let (log, _) = tokio::sync::mpsc::channel(1);
            assert!(strict.run(Command::default(), log.clone()).await.is_ok());
            active.store(true, Ordering::Release);
            assert!(
                strict
                    .run(
                        Command {
                            network: true,
                            ..Default::default()
                        },
                        log.clone()
                    )
                    .await
                    .is_ok()
            );
            assert_eq!(
                strict.run(Command::default(), log).await.is_ok(),
                provide_readback
            );
            assert_eq!(
                *inner.calls.lock().unwrap(),
                [(false, false), (true, false), (false, true)]
            );
        }
    }
}
