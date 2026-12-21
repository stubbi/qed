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
//! long a check takes, never what it decides. `qed_step_memory_retries_total` counts those retries
//! by environment and role, beside `qed_step_memory_sized_total`, the steps the table sized.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use async_trait::async_trait;
use prometheus::{IntCounterVec, Opts};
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

    fn name(self) -> &'static str {
        match self {
            Role::Build => "build",
            Role::Export => "export",
            Role::Kernel => "kernel",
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

    /// The environments and roles the table names.
    pub fn entries(&self) -> impl Iterator<Item = (&str, Role)> {
        self.0.keys().map(|(e, r)| (e.as_str(), *r))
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

static SIZED: LazyLock<IntCounterVec> = LazyLock::new(|| {
    let c = IntCounterVec::new(
        Opts::new(
            "qed_step_memory_sized_total",
            "Steps of a small source run that requested their role's memory from the step \
             memory table (QED_STEP_MEMORY_BY_ENVIRONMENT), by environment and role",
        ),
        &["environment", "role"],
    )
    .expect("valid metric");
    let _ = crate::metrics::REGISTRY.register(Box::new(c.clone()));
    c
});

static RETRIES: LazyLock<IntCounterVec> = LazyLock::new(|| {
    let c = IntCounterVec::new(
        Opts::new(
            "qed_step_memory_retries_total",
            "Steps the step memory table sized that ran once more with QED_STEP_MEMORY: they \
             were ended for memory, or by a runtime error that may be such an end. The table is \
             too small for the environment and role when these grow beside \
             qed_step_memory_sized_total",
        ),
        &["environment", "role"],
    )
    .expect("valid metric");
    let _ = crate::metrics::REGISTRY.register(Box::new(c.clone()));
    c
});

/// Expose both counters at zero for each environment and role of `table` from start-up, so that
/// an alert sees the first retry.
pub fn describe_metrics(table: &Table) {
    for (environment, role) in table.entries() {
        SIZED.with_label_values(&[environment, role.name()]);
        RETRIES.with_label_values(&[environment, role.name()]);
    }
}

/// An executor whose steps of one run in `environment` request their role's memory of `sizes`
/// where nothing else set what they request. A library replay root's attempt, the counted replay
/// canary and its retry keep their own.
pub struct Sized<'a> {
    inner: &'a dyn Executor,
    environment: String,
    sizes: Option<Sizes>,
    fc_build_retry: bool,
}

impl<'a> Sized<'a> {
    pub fn new(inner: &'a dyn Executor, environment: &str, sizes: Option<Sizes>) -> Sized<'a> {
        Sized {
            inner,
            environment: environment.to_string(),
            sizes,
            fc_build_retry: false,
        }
    }

    /// A new job attempt gets its own work directory. Never rerun a writable
    /// command in place. The two equal limits keep the executor to one try.
    pub fn after_build_fault(&mut self, reason: &str) {
        self.fc_build_retry = self.environment == "v4.33.1-fc-9097e2f9"
            && matches!(
                reason,
                "build:solution: out of memory: the step used all of the 10240 MiB it may use"
                    | "build:solution: out of memory: the step used all of the 16384 MiB it may use"
            );
    }

    /// `cmd` with its role's memory, and the role, when the table sizes it.
    fn size(&self, mut cmd: Command) -> (Command, Option<Role>) {
        if self.fc_build_retry
            && Role::of(&cmd) == Some(Role::Build)
            && cmd.memory.is_none()
            && cmd.retry_memory.is_none()
            && !cmd.replay_memory_canary
            && cmd.replay_retry_deadline.is_none()
        {
            cmd.memory = Some(16 << 30);
            cmd.retry_memory = cmd.memory;
            return (cmd, None);
        }
        let sized = self
            .sizes
            .as_ref()
            .zip(Role::of(&cmd))
            .and_then(|(sizes, role)| Some((role, *sizes.get(&role)?)));
        match sized {
            Some((role, memory))
                if cmd.memory.is_none()
                    && cmd.retry_memory.is_none()
                    && !cmd.replay_memory_canary
                    && cmd.replay_retry_deadline.is_none() =>
            {
                cmd.memory = Some(memory);
                (cmd, Some(role))
            }
            _ => (cmd, None),
        }
    }
}

#[async_trait]
impl Executor for Sized<'_> {
    async fn run(&self, cmd: Command, log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        let (cmd, role) = self.size(cmd);
        let outcome = self.inner.run(cmd, log).await;
        if let Some(role) = role {
            let labels = [self.environment.as_str(), role.name()];
            SIZED.with_label_values(&labels).inc();
            if outcome.as_ref().is_ok_and(|o| {
                o.ran_out_of_memory_at.is_some() || o.ran_again_after_runtime_error_at.is_some()
            }) {
                RETRIES.with_label_values(&labels).inc();
            }
        }
        outcome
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

    #[test]
    fn only_a_fresh_fc_build_after_the_solution_hit_its_limit_gets_more_memory() {
        let inner = Asked(Mutex::new(vec![]));
        let build = Command {
            stage: Stage::Build,
            ..Default::default()
        };
        let reason = "build:solution: out of memory: the step used all of the 10240 MiB it may use";
        let mut sized = Sized::new(&inner, "v4.33.1-fc-9097e2f9", None);
        assert_eq!(sized.size(build.clone()).0.memory, None);
        sized.after_build_fault("timeout");
        assert_eq!(sized.size(build.clone()).0.memory, None);
        sized.after_build_fault(reason);
        let (cmd, role) = sized.size(build.clone());
        assert_eq!(
            (cmd.memory, cmd.retry_memory, role),
            (Some(16 << 30), Some(16 << 30), None)
        );
        assert_eq!(sized.size(Command::default()).0.memory, None);
        assert_eq!(
            sized
                .size(Command {
                    network: true,
                    ..build.clone()
                })
                .0
                .memory,
            None
        );
        assert_eq!(
            sized
                .size(Command {
                    memory: Some(1 << 30),
                    ..build.clone()
                })
                .0
                .memory,
            Some(1 << 30)
        );
        let mut core = Sized::new(&inner, "v4.33.1-core", None);
        core.after_build_fault(reason);
        assert_eq!(core.size(build).0.memory, None);
    }

    /// A step asks for its role's memory unless the pipeline set its own, or it is a library
    /// replay root's attempt or the counted replay canary and its full retry, or it has network.
    #[tokio::test]
    async fn the_table_sizes_only_steps_without_a_request_of_their_own() {
        let inner = Asked(Mutex::new(vec![]));
        let sized = Sized::new(
            &inner,
            "e",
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
        let plain = Sized::new(&inner, "e", None);
        plain.run(base, log).await.unwrap();
        assert_eq!(inner.0.lock().unwrap().last(), Some(&None));
    }

    /// Ends for memory, as the Kubernetes executor reports a step it ran once more.
    struct Retried;

    #[async_trait]
    impl Executor for Retried {
        async fn run(&self, cmd: Command, _log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
            Ok(Outcome {
                ran_out_of_memory_at: (cmd.stage == Stage::Build).then_some(1 << 30),
                ran_again_after_runtime_error_at: cmd.stdout_to.is_some().then_some(1 << 30),
                ..Outcome::default()
            })
        }
        fn sandbox(&self) -> String {
            "retried".into()
        }
        fn image(&self) -> String {
            "image".into()
        }
        fn host(&self) -> String {
            "host".into()
        }
    }

    /// Each step the table sized counts by environment and role, and so does each such step that
    /// ran once more with `QED_STEP_MEMORY`; steps the table did not size count in neither.
    #[tokio::test]
    async fn retries_of_sized_steps_are_counted_by_environment_and_role() {
        let environment = "retry-test";
        let table = Table::parse(Some(&format!(
            "{environment}:build=1Gi,{environment}:export=1Gi,{environment}:kernel=1Gi"
        )))
        .unwrap();
        describe_metrics(&table);
        let count =
            |c: &IntCounterVec, role: Role| c.with_label_values(&[environment, role.name()]).get();
        let exposed = crate::metrics::render();
        assert!(
            exposed.contains(&format!(
                "qed_step_memory_retries_total{{environment=\"{environment}\",role=\"kernel\"}} 0"
            )),
            "{exposed}"
        );
        let sized = Sized::new(
            &Retried,
            environment,
            table.for_run(environment, &source("def x := 1")),
        );
        let (log, _) = tokio::sync::mpsc::channel(1);
        let base = Command::default();
        for cmd in [
            Command {
                stage: Stage::Build,
                ..base.clone()
            },
            Command {
                stdout_to: Some("/work/export".into()),
                ..base.clone()
            },
            base.clone(),
            base.clone(),
            // Its own request: not sized, so not counted, though it ran once more.
            Command {
                stage: Stage::Build,
                memory: Some(4 << 30),
                ..base.clone()
            },
        ] {
            sized.run(cmd, log.clone()).await.unwrap();
        }
        assert_eq!(count(&SIZED, Role::Build), 1);
        assert_eq!(count(&RETRIES, Role::Build), 1);
        assert_eq!(count(&SIZED, Role::Export), 1);
        assert_eq!(count(&RETRIES, Role::Export), 1);
        assert_eq!(count(&SIZED, Role::Kernel), 2);
        assert_eq!(count(&RETRIES, Role::Kernel), 0);
    }
}
