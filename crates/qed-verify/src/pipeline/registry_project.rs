//! Registry producer entry into the ordinary project verification pipeline.
//!
//! This first profile builds dependency-free repositories, and requires exact run
//! isolation. The resolver supplies the selected source/build identities. This
//! path is not selected by the worker until package artifact admission is wired.

use std::{path::Path, time::Duration};

use anyhow::{Context as _, ensure};
use async_trait::async_trait;
use qed_core::project::RepoId;

use super::{Context, Executor, Outcome, ProjectSpec};
use crate::{
    local::Command, registry_build::RegistryBuildSpec, telemetry::StrictDependencyReadback,
};

/// Check the exact requested project and the independently selected environment
/// before any fetch or build. Unsupported input goes through the ordinary path in
/// a new run, not a purported registry verification.
pub(super) fn validate_entry(
    ctx: &Context<'_>,
    spec: &ProjectSpec,
    registry: &RegistryBuildSpec<'_>,
) -> anyhow::Result<()> {
    registry.inputs.key()?;
    ensure!(
        spec.repo.starts_with("https://")
            && RepoId::parse(&spec.repo)?.key() == registry.inputs.repository
            && spec.commit.len() == 40
            && spec.commit == registry.inputs.commit
            && spec.path.as_deref().unwrap_or_default() == registry.inputs.subdirectory,
        "the repository subject differs from the selected package source"
    );
    ensure!(
        registry.work == ctx.work
            && registry.toolchain == ctx.env.toolchain_dir
            && registry.toolchain_manifest.release() == ctx.env.toolchain
            && registry.build_profile.release() == ctx.env.toolchain,
        "the selected package build differs from the verification environment"
    );
    ensure!(
        ctx.env.lean_path.is_empty()
            && ctx.env.packages.is_empty()
            && ctx.env.packages_dir.is_none(),
        "the registry producer needs a core-only verification environment"
    );
    // Initial admission qualifies ordinary module import modes. Package dependency
    // consumption requires its own immutable delivery evidence before this gate is expanded.
    ensure!(
        registry.closure.packages().is_empty() && registry.selected_packages.is_empty(),
        "registry dependency delivery has not been qualified for this run"
    );
    let image = ctx.executor.image();
    ensure!(
        ctx.executor.sandbox() == "job:gvisor-qed"
            && ctx.env.images.get("verify") == Some(&image)
            && StrictDependencyReadback::pinned_digest(&image)
                == Some(registry.build_profile.verifier_image_sha256()),
        "the registry producer requires the selected immutable gVisor executor image"
    );
    Ok(())
}

/// Move the already fetched private project to the code-owned source mount. The
/// Git metadata is never part of the mounted source inventory. The next operation
/// compares the entire frozen source to the selected exact SourceTree.
pub(super) fn stage_fetched_source(
    work: &Path,
    fetched: &Path,
    project: &Path,
) -> anyhow::Result<()> {
    crate::package_build::directory(work)?;
    crate::package_build::directory(fetched)?;
    crate::package_build::directory(project)?;
    ensure!(
        fetched.starts_with(work) && project.starts_with(fetched),
        "fetched project is outside its run"
    );
    let source = work.join("source");
    ensure!(
        source
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "the registry source mount is not fresh"
    );
    if project == fetched {
        let git = fetched.join(".git");
        match git.symlink_metadata() {
            Ok(m) => {
                ensure!(
                    m.is_dir() && git.canonicalize()? == git,
                    "fetched Git metadata is not a directory"
                );
                let history = fetched
                    .parent()
                    .context("fetched project has no parent")?
                    .join("git-history");
                ensure!(
                    history
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
                    "the Git history destination is not fresh"
                );
                std::fs::rename(git, history)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    std::fs::rename(project, source)?;
    Ok(())
}

/// Apply strict terminal readback to every offline command in this project run,
/// including export and every kernel. No selection can weaken an ordinary verdict.
pub(super) struct RegistryExecutor<'a> {
    pub inner: &'a dyn Executor,
    pub image: &'a str,
}

#[async_trait]
impl Executor for RegistryExecutor<'_> {
    async fn run(
        &self,
        mut cmd: Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<Outcome> {
        let offline = !cmd.network;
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
        stage_fetched_source(&work, &fetched, &fetched).unwrap();
        assert_eq!(
            std::fs::read(work.join("source/Main.lean")).unwrap(),
            b"theorem here : True := True.intro\n"
        );
        assert!(!work.join("source/.git").exists());
        assert!(work.join("fetch-tmp/git-history/HEAD").is_file());
        assert!(!fetched.exists());

        let temp = tempfile::tempdir().unwrap();
        let work = root(&temp);
        let fetched = work.join("fetch-tmp/src");
        std::fs::create_dir_all(fetched.join(".git")).unwrap();
        let nested = fetched.join("lean");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(nested.join("Main.lean"), b"source").unwrap();
        std::fs::write(fetched.join("other.txt"), b"not selected").unwrap();
        stage_fetched_source(&work, &fetched, &nested).unwrap();
        assert_eq!(
            std::fs::read(work.join("source/Main.lean")).unwrap(),
            b"source"
        );
        assert!(!work.join("source/other.txt").exists());
        assert!(fetched.join(".git").is_dir());
        assert!(stage_fetched_source(&work, &fetched, &fetched).is_err());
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
            let strict = RegistryExecutor {
                inner: &inner,
                image: &image,
            };
            let (log, _) = tokio::sync::mpsc::channel(1);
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
            assert_eq!(*inner.calls.lock().unwrap(), [(true, false), (false, true)]);
        }
    }
}
