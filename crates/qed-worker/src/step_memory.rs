//! The memory a step of a small source run requests, by environment (ADR 0055, "Capacity").
//!
//! Every step requests `QED_STEP_MEMORY` (10 GiB in production) unless QED measured less for it
//! (`Command::memory`). A run's steps share `QED_RUN_MEMORY` (20 GiB) on one node, so the six
//! counted kernels of a course check ran two at a time, and two step pods filled a node. A
//! standalone source whose header imports no module (only the prelude, `Init`) needs far less in
//! an environment without packages: its build, its export of the closure of `Init` and each kernel
//! of that export. The table holds that need, measured in CI under gVisor as the step pod's cgroup
//! counts it, with headroom ([`MEASURED`]). Such a run's steps request it; any other run, and any
//! environment the table does not name, keeps `QED_STEP_MEMORY`.
//!
//! The request is the pod's limit too, so a node is never promised more memory than it has. A step
//! that needs more than it asked for is ended by the limit, and the Kubernetes executor runs it
//! once more with `QED_STEP_MEMORY` (`KubeExecutor::run_with_memory_retry`); if that ends the same
//! way the step is a fault, never a verdict. The table changes when a step is retried, and so how
//! long a check takes, never what it decides.

use std::collections::BTreeMap;
use std::path::Path;

use async_trait::async_trait;
use qed_verify::local::{Command, Outcome};
use qed_verify::pipeline::Executor;
use qed_verify::spec::Spec;
use tokio::sync::mpsc::Sender;

/// Measured on the fake cluster under the pinned runsc with production's verifier image, as the
/// peak of the step pod's memory cgroup over every step of a course check and of a trivial
/// theorem, then doubled and rounded up to a whole 256 MiB (docs/verification.md, "Step memory";
/// the pull request of ADR 0055's lane gives the runs).
pub const MEASURED: &[(&str, &str)] = &[("v4.36.0-core", "2Gi"), ("v4.33.1-core", "2Gi")];

/// The least a table entry may ask for: what a `collect` Job of the run requests.
const LEAST: u64 = 512 << 20;

/// Environment to the bytes one step of a small source run requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table(BTreeMap<String, u64>);

impl Default for Table {
    fn default() -> Table {
        Table::parse(None).expect("the measured table parses")
    }
}

impl Table {
    /// `QED_STEP_MEMORY_BY_ENVIRONMENT`: unset for [`MEASURED`], `off` for none, or
    /// `<environment>=<memory>,…`, which replaces the measured table.
    pub fn parse(setting: Option<&str>) -> anyhow::Result<Table> {
        let entries: Vec<(String, String)> = match setting.map(str::trim) {
            None => MEASURED
                .iter()
                .map(|(e, m)| (e.to_string(), m.to_string()))
                .collect(),
            Some("off") => vec![],
            Some(list) => list
                .split(',')
                .map(|entry| {
                    entry
                        .split_once('=')
                        .map(|(e, m)| (e.trim().to_string(), m.trim().to_string()))
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "QED_STEP_MEMORY_BY_ENVIRONMENT entry {entry:?} is not <environment>=<memory>"
                            )
                        })
                })
                .collect::<anyhow::Result<_>>()?,
        };
        let mut table = BTreeMap::new();
        for (environment, memory) in entries {
            anyhow::ensure!(
                !environment.is_empty(),
                "QED_STEP_MEMORY_BY_ENVIRONMENT names no environment in {environment}={memory}"
            );
            let bytes = crate::kube::spec::bytes(&memory).map_err(|e| {
                anyhow::anyhow!("QED_STEP_MEMORY_BY_ENVIRONMENT: {environment}={memory}: {e}")
            })?;
            anyhow::ensure!(
                (LEAST..=64 << 30).contains(&bytes),
                "QED_STEP_MEMORY_BY_ENVIRONMENT: {environment}={memory} is outside 512Mi to 64Gi"
            );
            anyhow::ensure!(
                table.insert(environment.clone(), bytes).is_none(),
                "QED_STEP_MEMORY_BY_ENVIRONMENT names {environment} twice"
            );
        }
        Ok(Table(table))
    }

    /// What each step of a run of `spec` in `environment` requests, when the table sizes it: a
    /// standalone source that imports no module, in an environment the table names. `None` keeps
    /// the executor's own request.
    pub fn for_run(&self, environment: &str, spec: &Spec) -> Option<u64> {
        match spec {
            Spec::Source(s) if imports_nothing(s.revision.lean()) => {
                self.0.get(environment).copied()
            }
            _ => None,
        }
    }
}

/// Whether a Lean file's header names no module: no line starts with `import`, after any of the
/// header's modifiers. A file this misreads as importing nothing (an `import` after a comment on
/// the same line) only asks for too little: its step runs once more with `QED_STEP_MEMORY`.
pub fn imports_nothing(lean: &str) -> bool {
    !lean.lines().any(|line| {
        let mut words = line.split_whitespace();
        let mut word = words.next();
        while matches!(word, Some("public" | "private" | "meta")) {
            word = words.next();
        }
        word.is_some_and(|w| w == "import" || w.starts_with("import/-"))
    })
}

/// An executor whose steps of one run request `memory` where nothing else set what they request.
/// A library replay root's attempt, the counted replay canary and its retry keep their own.
pub struct Sized<'a> {
    inner: &'a dyn Executor,
    memory: Option<u64>,
}

impl<'a> Sized<'a> {
    pub fn new(inner: &'a dyn Executor, memory: Option<u64>) -> Sized<'a> {
        Sized { inner, memory }
    }

    fn size(&self, mut cmd: Command) -> Command {
        if let Some(memory) = self.memory
            && cmd.memory.is_none()
            && cmd.retry_memory.is_none()
            && !cmd.replay_memory_canary
            && cmd.replay_retry_deadline.is_none()
        {
            cmd.memory = Some(memory);
        }
        cmd
    }
}

#[async_trait]
impl Executor for Sized<'_> {
    async fn run(&self, cmd: Command, log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        self.inner.run(self.size(cmd), log).await
    }

    async fn run_batch(
        &self,
        batch: Vec<qed_verify::group::BatchCommand>,
    ) -> Vec<anyhow::Result<Outcome>> {
        self.inner.run_batch(batch).await
    }

    fn batches_share_a_sandbox(&self) -> bool {
        self.inner.batches_share_a_sandbox()
    }

    fn batch_sandbox(&self) -> String {
        self.inner.batch_sandbox()
    }

    async fn finish(&self, work: &Path) {
        self.inner.finish(work).await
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

    fn steps_at_once(&self) -> usize {
        self.inner.steps_at_once()
    }

    fn minimum_step_timeout(&self) -> std::time::Duration {
        self.inner.minimum_step_timeout()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn source(lean: &str) -> Spec {
        Spec::Source(qed_verify::spec::SourceSpec {
            revision: qed_source::Revision::new(
                "leanprover/lean4:v4.36.0".into(),
                lean.into(),
                None,
            )
            .unwrap(),
        })
    }

    #[test]
    fn the_measured_table_parses_and_a_setting_replaces_it() {
        let measured = Table::default();
        assert_eq!(
            measured.for_run("v4.36.0-core", &source("theorem t : True := trivial")),
            Some(2 << 30)
        );
        assert_eq!(Table::parse(Some("off")).unwrap(), Table(BTreeMap::new()));
        let set = Table::parse(Some("v4.36.0-core=3Gi, e=1536Mi")).unwrap();
        assert_eq!(set.0["v4.36.0-core"], 3 << 30);
        assert_eq!(set.0["e"], 1536 << 20);
        for bad in [
            "v4.36.0-core",
            "=2Gi",
            "e=256Mi",
            "e=65Gi",
            "e=2Gi,e=3Gi",
            "e=two",
        ] {
            assert!(Table::parse(Some(bad)).is_err(), "{bad}");
        }
    }

    /// Only a standalone source that imports nothing, in a named environment, is sized.
    #[test]
    fn only_small_sources_in_measured_environments_are_sized() {
        let t = Table::default();
        let course = "-- Lean 4 from scratch, episode 0.1, task 1\n\ntheorem qed_example_1 : 2 + 2 = 4 := rfl\n";
        assert_eq!(t.for_run("v4.36.0-core", &source(course)), Some(2 << 30));
        assert_eq!(t.for_run("v4.33.1-fc-9097e2f9", &source(course)), None);
        for importing in [
            "import Lean\ntheorem t : True := trivial",
            "  import Std.Data\n",
            "module\npublic import Lean.Elab\n",
            "public meta import Lean\n",
            "import/- why -/Lean\n",
        ] {
            assert!(!imports_nothing(importing), "{importing}");
            assert_eq!(t.for_run("v4.36.0-core", &source(importing)), None);
        }
        for alone in [
            "prelude\ntheorem t : True := trivial",
            "-- we import nothing\ntheorem important : True := trivial",
            "def imports := 1",
        ] {
            assert!(imports_nothing(alone), "{alone}");
        }
    }

    struct Asked(Mutex<Vec<Option<u64>>>);

    #[async_trait]
    impl Executor for Asked {
        async fn run(&self, cmd: Command, _log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
            self.0.lock().unwrap().push(cmd.memory);
            Ok(Outcome::default())
        }
        fn sandbox(&self) -> String {
            "asked".into()
        }
        fn image(&self) -> String {
            "image".into()
        }
        fn host(&self) -> String {
            "host".into()
        }
    }

    /// A step asks for the table's memory unless the pipeline set its own, or it is a library
    /// replay root's attempt or the counted replay canary and its full retry.
    #[tokio::test]
    async fn the_table_sizes_only_steps_without_a_request_of_their_own() {
        let inner = Asked(Mutex::new(vec![]));
        let sized = Sized::new(&inner, Some(2 << 30));
        let (log, _) = tokio::sync::mpsc::channel(1);
        let base = Command::default();
        let commands = [
            base.clone(),
            Command {
                memory: Some(512 << 20),
                ..base.clone()
            },
            Command {
                retry_memory: Some(16 << 30),
                ..base.clone()
            },
            Command {
                replay_memory_canary: true,
                ..base.clone()
            },
            Command {
                replay_retry_deadline: Some(std::time::Instant::now()),
                ..base.clone()
            },
        ];
        for c in commands {
            sized.run(c, log.clone()).await.unwrap();
        }
        assert_eq!(
            *inner.0.lock().unwrap(),
            [Some(2 << 30), Some(512 << 20), None, None, None]
        );
        let plain = Sized::new(&inner, None);
        plain.run(base, log).await.unwrap();
        assert_eq!(inner.0.lock().unwrap().last(), Some(&None));
    }
}
