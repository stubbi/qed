//! The memory a step of a small source run requests, by environment and role (ADR 0055,
//! "Capacity").
//!
//! Every step requests `QED_STEP_MEMORY` (10 GiB in production) unless QED measured less for it
//! (`Command::memory`). A run's steps share `QED_RUN_MEMORY` (20 GiB) on one node, so the six
//! counted kernels of a course check ran two at a time, and the `qed-verify` quota's 81 GiB held
//! about seven step pods. A standalone source whose header imports no module (only the prelude,
//! `Init`) needs far less in an environment without packages: its build, its export of the closure
//! of `Init` and each kernel of that export. The table holds that need by role, measured in CI under
//! gVisor as the step pod's cgroup counts it, with headroom ([`MEASURED`]). Such a run's steps
//! request it; any other run, role or environment keeps `QED_STEP_MEMORY`.
//!
//! The request is the pod's limit too, so a node is never promised more memory than it has. A step
//! that needs more than it asked for is ended by the limit, and the Kubernetes executor runs it
//! once more with `QED_STEP_MEMORY` (`KubeExecutor::run_with_memory_retry`); if that ends the same
//! way the step is a fault, never a verdict. The table changes when a step is retried, and so how
//! long a check takes, never what it decides.

use std::collections::BTreeMap;
use std::path::Path;

use async_trait::async_trait;
use qed_verify::local::{Command, Outcome, Stage};
use qed_verify::pipeline::Executor;
use qed_verify::spec::Spec;
use tokio::sync::mpsc::Sender;

/// Measured on the fake cluster under the pinned runsc with production's verifier image: the peak
/// of each step's memory cgroup over three course checks, twice in each environment
/// (`kube/tests/course.rs`; docs/verification.md, "Step memory by environment", has the peaks). The
/// highest were 463 MiB for a build (with the oleans it read first), 350 MiB for an export and 123
/// MiB for a kernel. Each role asks for at least twice its peak: 1 GiB, which is also the least a
/// step asks for (`QED_STEP_MEMORY_MIN`). A kernel would do with 512 MiB, but the executor raises
/// any request to that floor, which other measured steps share.
pub const MEASURED: &[(&str, Role, &str)] = &[
    ("v4.36.0-core", Role::Build, "1Gi"),
    ("v4.36.0-core", Role::Export, "1Gi"),
    ("v4.36.0-core", Role::Kernel, "1Gi"),
    ("v4.33.1-core", Role::Build, "1Gi"),
    ("v4.33.1-core", Role::Export, "1Gi"),
    ("v4.33.1-core", Role::Kernel, "1Gi"),
];

/// The least a table entry may ask for: what a `collect` Job of the run requests.
const LEAST: u64 = 512 << 20;

/// What a step of a source run does, as its command shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    /// `lake build` or `lean -o`: the only build-stage step.
    Build,
    /// A replay-stage step that writes: the export.
    Export,
    /// A replay-stage step that only reads: a kernel.
    Kernel,
}

impl Role {
    /// The role of `cmd`; `None` for a step with network, which keeps its own memory.
    pub fn of(cmd: &Command) -> Option<Role> {
        if cmd.network {
            return None;
        }
        match cmd.stage {
            Stage::Fetch => None,
            Stage::Build => Some(Role::Build),
            Stage::Replay
                if cmd.rw.is_empty() && cmd.stdout_to.is_none() && cmd.prestage.is_none() =>
            {
                Some(Role::Kernel)
            }
            Stage::Replay => Some(Role::Export),
        }
    }

    fn parse(name: &str) -> Option<Role> {
        match name {
            "build" => Some(Role::Build),
            "export" => Some(Role::Export),
            "kernel" => Some(Role::Kernel),
            _ => None,
        }
    }
}

/// What each role of one run's steps requests.
pub type Sizes = BTreeMap<Role, u64>;

/// Environment and role to the bytes one step of a small source run requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table(BTreeMap<(String, Role), u64>);

impl Default for Table {
    fn default() -> Table {
        Table::parse(None).expect("the measured table parses")
    }
}

impl Table {
    /// `QED_STEP_MEMORY_BY_ENVIRONMENT`: unset for [`MEASURED`], `off` for none, or
    /// `<environment>:<build|export|kernel>=<memory>,…`, which replaces the measured table.
    pub fn parse(setting: Option<&str>) -> anyhow::Result<Table> {
        let mut table = BTreeMap::new();
        let mut add = |environment: &str, role: Role, memory: &str| -> anyhow::Result<()> {
            anyhow::ensure!(
                !environment.is_empty(),
                "QED_STEP_MEMORY_BY_ENVIRONMENT names no environment for {memory}"
            );
            let bytes = crate::kube::spec::bytes(memory).map_err(|e| {
                anyhow::anyhow!("QED_STEP_MEMORY_BY_ENVIRONMENT: {environment}={memory}: {e}")
            })?;
            anyhow::ensure!(
                (LEAST..=64 << 30).contains(&bytes),
                "QED_STEP_MEMORY_BY_ENVIRONMENT: {environment}={memory} is outside 512Mi to 64Gi"
            );
            anyhow::ensure!(
                table
                    .insert((environment.to_string(), role), bytes)
                    .is_none(),
                "QED_STEP_MEMORY_BY_ENVIRONMENT names {environment} {role:?} twice"
            );
            Ok(())
        };
        match setting.map(str::trim) {
            None => {
                for (environment, role, memory) in MEASURED {
                    add(environment, *role, memory)?;
                }
            }
            Some("off") => {}
            Some(list) => {
                for entry in list.split(',') {
                    let parsed = entry.split_once('=').and_then(|(key, memory)| {
                        let (environment, role) = key.trim().rsplit_once(':')?;
                        Some((environment.trim(), Role::parse(role.trim())?, memory.trim()))
                    });
                    let Some((environment, role, memory)) = parsed else {
                        anyhow::bail!(
                            "QED_STEP_MEMORY_BY_ENVIRONMENT entry {entry:?} is not \
                             <environment>:<build|export|kernel>=<memory>"
                        );
                    };
                    add(environment, role, memory)?;
                }
            }
        }
        Ok(Table(table))
    }

    /// What the steps of a run of `spec` in `environment` request by role, when the table sizes
    /// them: a standalone source that imports no module, in an environment the table names. `None`
    /// keeps the executor's own request for every step.
    pub fn for_run(&self, environment: &str, spec: &Spec) -> Option<Sizes> {
        let Spec::Source(s) = spec else {
            return None;
        };
        if !imports_nothing(s.revision.lean()) {
            return None;
        }
        let sizes: Sizes = self
            .0
            .iter()
            .filter(|((e, _), _)| e == environment)
            .map(|((_, role), bytes)| (*role, *bytes))
            .collect();
        (!sizes.is_empty()).then_some(sizes)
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

/// An executor whose steps of one run request their role's memory of `sizes` where nothing else
/// set what they request. A library replay root's attempt, the counted replay canary and its retry
/// keep their own.
pub struct Sized<'a> {
    inner: &'a dyn Executor,
    sizes: Option<Sizes>,
}

impl<'a> Sized<'a> {
    pub fn new(inner: &'a dyn Executor, sizes: Option<Sizes>) -> Sized<'a> {
        Sized { inner, sizes }
    }

    fn size(&self, mut cmd: Command) -> Command {
        let memory = self
            .sizes
            .as_ref()
            .zip(Role::of(&cmd))
            .and_then(|(sizes, role)| sizes.get(&role).copied());
        if let Some(memory) = memory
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
        Spec::Source(crate::testing::source_spec(
            "leanprover/lean4:v4.36.0",
            lean,
        ))
    }

    fn sizes(entries: &[(Role, u64)]) -> Option<Sizes> {
        Some(entries.iter().copied().collect())
    }

    #[test]
    fn the_measured_table_parses_and_a_setting_replaces_it() {
        let measured = Table::default();
        let sized = measured
            .for_run("v4.36.0-core", &source("theorem t : True := trivial"))
            .unwrap();
        assert_eq!(
            sized.keys().copied().collect::<Vec<_>>(),
            [Role::Build, Role::Export, Role::Kernel]
        );
        assert!(
            sized.values().all(|b| (LEAST..=2 << 30).contains(b)),
            "{sized:?}"
        );
        assert_eq!(Table::parse(Some("off")).unwrap(), Table(BTreeMap::new()));
        let set = Table::parse(Some("v4.36.0-core:build=3Gi, e:kernel=1536Mi")).unwrap();
        assert_eq!(
            set.for_run("v4.36.0-core", &source("def x := 1")),
            sizes(&[(Role::Build, 3 << 30)])
        );
        assert_eq!(
            set.for_run("e", &source("def x := 1")),
            sizes(&[(Role::Kernel, 1536 << 20)])
        );
        for bad in [
            "v4.36.0-core=2Gi",
            "v4.36.0-core:build",
            ":build=2Gi",
            "e:fetch=2Gi",
            "e:kernel=256Mi",
            "e:kernel=65Gi",
            "e:kernel=2Gi,e:kernel=3Gi",
            "e:kernel=two",
        ] {
            assert!(Table::parse(Some(bad)).is_err(), "{bad}");
        }
    }

    /// Only a standalone source that imports nothing, in a named environment, is sized.
    #[test]
    fn only_small_sources_in_measured_environments_are_sized() {
        let t = Table::default();
        let course = "-- Lean 4 from scratch, episode 0.1, task 1\n\ntheorem qed_example_1 : 2 + 2 = 4 := rfl\n";
        assert!(t.for_run("v4.36.0-core", &source(course)).is_some());
        assert!(t.for_run("v4.33.1-core", &source(course)).is_some());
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

    /// A step asks for its role's memory unless the pipeline set its own, or it is a library
    /// replay root's attempt or the counted replay canary and its full retry, or it has network.
    #[tokio::test]
    async fn the_table_sizes_only_steps_without_a_request_of_their_own() {
        let inner = Asked(Mutex::new(vec![]));
        let sized = Sized::new(
            &inner,
            sizes(&[
                (Role::Build, 3 << 30),
                (Role::Export, 2 << 30),
                (Role::Kernel, 1 << 30),
            ]),
        );
        let (log, _) = tokio::sync::mpsc::channel(1);
        let base = Command::default();
        let commands = [
            Command {
                stage: Stage::Build,
                ..base.clone()
            },
            Command {
                stdout_to: Some("/work/export".into()),
                ..base.clone()
            },
            base.clone(),
            Command {
                network: true,
                stage: Stage::Fetch,
                ..base.clone()
            },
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
            [
                Some(3 << 30),
                Some(2 << 30),
                Some(1 << 30),
                None,
                Some(512 << 20),
                None,
                None,
                None
            ]
        );
        let plain = Sized::new(&inner, None);
        plain.run(base, log).await.unwrap();
        assert_eq!(inner.0.lock().unwrap().last(), Some(&None));
    }
}
