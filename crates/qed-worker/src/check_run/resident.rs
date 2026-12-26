//! Opt-in lane with a bounded operator allowlist of exact public library import lists.
//! No request can cause an arbitrary module name to appear in a pod or create a new pool.
use super::{
    Serving,
    seams::{Attempted, KernelJob, KernelRun, Kernels, NoSlots, Read},
    steps,
};
use crate::slots::{PoolSpec, SlotClaim, Slots};
use anyhow::{Context, ensure};
use async_trait::async_trait;
use qed_core::{
    export_check::{
        Accounts, Request,
        rules::{Ended, Limit},
    },
    run::StepKind,
};
use qed_verify::{
    env::KernelSpec,
    kernel_export as ke,
    slot::{Plan, PlanInput, PlanSource, RoleKind},
};
use std::{sync::Arc, time::Duration};

/// The most bytes of one kernel's request. JSON at most doubles a canonical line, so it holds the
/// largest form an account may send ([`Accounts::canonical_bytes`]).
const MAX_WIRE_BYTES: usize = 25 << 20;
pub(super) const FC: &str = "v4.33.1-fc-9097e2f9";

type Closures = std::collections::BTreeSet<Vec<String>>;

fn allowed_closures(value: &str) -> anyhow::Result<Closures> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Config {
        Single(Vec<String>),
        Several(Vec<Vec<String>>),
    }
    ensure!(
        value.len() <= 96 * 1024,
        "FC import configuration too large"
    );
    let lists = match serde_json::from_str(value)? {
        Config::Single(one) => vec![one],
        Config::Several(lists) => lists,
    };
    ensure!((1..=512).contains(&lists.len()), "invalid FC closure count");
    let mut allowed = Closures::new();
    for imports in lists {
        ensure!(
            ke::valid_resident_imports(&imports)
                && serde_json::to_vec(&imports)?.len() <= 16384
                && allowed.insert(imports),
            "invalid or repeated FC import list"
        );
    }
    Ok(allowed)
}

/// The import lists that `accounts` may send, as the configuration names them.
fn account_imports(accounts: Accounts) -> Closures {
    accounts
        .import_sets()
        .iter()
        .map(|set| set.iter().map(|m| m.to_string()).collect())
        .collect()
}

/// The least memory limit of a slot that imports Mathlib: the first on a node is charged about
/// 3.4 GiB of page cache while it reads the library (docs/operations.md).
const LIBRARY_MEMORY: u64 = 4 << 30;

/// The least slots that serve `accounts`. Two import lists need the full kept count, two ready
/// slots for each of four pools: with less, the pools that are short take every slot that other
/// environments need.
fn least_slots(accounts: Accounts) -> usize {
    match accounts {
        Accounts::Init => 2,
        Accounts::Library => 8,
    }
}

/// The most bytes of a canonical form in a mode.
fn canonical_bytes(accounts: Option<Accounts>) -> u64 {
    accounts.map_or(1 << 20, Accounts::canonical_bytes)
}

/// The most bytes of one kernel's request in a mode. The private trial keeps the first limit.
fn wire_bytes(accounts: Option<Accounts>) -> usize {
    match accounts {
        Some(Accounts::Library) => MAX_WIRE_BYTES,
        Some(Accounts::Init) | None => 4 << 20,
    }
}

/// Slots can hold the pairs of `accounts`, each with its largest request, and the operator named
/// exactly its import lists.
fn account_pool(settings: &crate::slots::Settings, imports: &Closures, accounts: Accounts) -> bool {
    settings.on()
        && settings.environments.contains(FC)
        && settings.ready > 0
        && settings.max >= least_slots(accounts)
        && settings.input_bytes >= wire_bytes(Some(accounts)) as u64
        && (accounts == Accounts::Init
            || crate::kube::spec::memory_bytes(&settings.library_memory)
                .is_ok_and(|m| m >= LIBRARY_MEMORY))
        && *imports == account_imports(accounts)
}

#[test]
fn standalone_checks_need_a_complete_init_pair() {
    let init = allowed_closures(r#"["Init"]"#).unwrap();
    let mut settings = crate::slots::Settings::default();
    settings.environments.insert(FC.into());
    settings.share = 10;
    settings.ready = 1;
    settings.max = 2;
    let ok = |s: &crate::slots::Settings, i: &Closures| account_pool(s, i, Accounts::Init);
    assert!(ok(&settings, &init));
    assert!(!ok(&settings, &allowed_closures(r#"["Mathlib"]"#).unwrap()));
    settings.max = 1;
    assert!(!ok(&settings, &init));
    settings.max = 2;
    settings.ready = 0;
    assert!(!ok(&settings, &init));
    settings.ready = 1;
    settings.share = 0;
    assert!(!ok(&settings, &init));
}

/// Library checks need both pairs, and the setting names the same lists as the access mode.
#[test]
fn library_checks_need_a_pair_for_init_and_one_for_mathlib() {
    let both = allowed_closures(r#"[["Init"],["Init","Mathlib"]]"#).unwrap();
    assert_eq!(both, account_imports(Accounts::Library));
    let mut settings = crate::slots::Settings::default();
    settings.environments.insert(FC.into());
    settings.share = 10;
    settings.ready = 1;
    settings.max = 8;
    assert!(!account_pool(&settings, &both, Accounts::Library));
    settings.library_memory = "4Gi".into();
    assert!(account_pool(&settings, &both, Accounts::Library));
    assert!(!account_pool(&settings, &both, Accounts::Init));
    settings.max = 7;
    assert!(!account_pool(&settings, &both, Accounts::Library));
    settings.max = 8;
    settings.input_bytes = 24 << 20;
    assert!(!account_pool(&settings, &both, Accounts::Library));
    settings.input_bytes = 64 << 20;
    for wrong in [
        r#"["Init"]"#,
        r#"["Init","Mathlib"]"#,
        r#"[["Init"],["Mathlib","Init"]]"#,
        r#"[["Init"],["Init","Mathlib"],["Init","Mathlib.Tactic"]]"#,
    ] {
        let wrong = allowed_closures(wrong).unwrap();
        assert!(!account_pool(&settings, &wrong, Accounts::Library));
    }
}

/// The lane keeps four pools for library checks, each kernel with each import list, and a slot
/// step of any of them reaches its pool at the memory of its list.
#[tokio::test]
async fn the_lane_keeps_a_pool_for_each_kernel_and_import_list() {
    use crate::slots::{Unserved, tests as fake};
    let image = format!("ghcr.io/stubbi/qed-env@sha256:{}", "a".repeat(64));
    let mut pod = fake::pod_settings();
    pod.environment_images.insert(FC.into(), image.clone());
    let mut settings = fake::settings();
    settings.environments.insert(FC.into());
    settings.library_memory = "4Gi".into();
    let verifier = pod.image.clone();
    let slots = fake::roomy(Slots::new(
        settings,
        pod,
        Arc::new(fake::FakeSlots::default()),
        Arc::new(fake::MemoryLeases::default()),
        4,
    ));
    let kernels = ["lean-4.33.1", "lean4lean-4.33.1"].map(super::builds::spec);
    let pods = steps::OneShotPods {
        cluster: Arc::new(steps::NoPods),
        settings: steps::PodSettings {
            image: verifier,
            ..Default::default()
        },
        kernels: [(FC.to_string(), kernels.to_vec())].into(),
        images: [(FC.to_string(), image)].into(),
        input: Arc::new(super::input::Mounted::default()),
    };
    let lane = Lane {
        trial: true,
        canonical: canonical_bytes(Some(Accounts::Library)),
        wire: wire_bytes(Some(Accounts::Library)),
        pair: Default::default(),
        slots,
        pods: Arc::new(pods),
        imports: account_imports(Accounts::Library),
    };
    let table = "b".repeat(64);
    let specs = lane.account_pair(&table).unwrap();
    let ids: std::collections::BTreeSet<_> = specs.iter().map(PoolSpec::id).collect();
    assert_eq!((specs.len(), ids.len()), (4, 4));
    let claim = crate::slots::SlotClaim {
        claim: fake::claim(),
        fence: None,
    };
    for spec in specs {
        let mathlib = spec.closure == ["Init", "Mathlib"];
        assert!(mathlib || spec.closure == ["Init"]);
        assert_eq!(spec.memory, if mathlib { "4Gi" } else { "1Gi" });
        let k = kernels
            .iter()
            .find(|k| Some(&k.name) == spec.kernel.as_ref());
        let image = &lane.pods.images[FC];
        let (plan, same) = lane.pool(k.unwrap(), image, &table, &spec.closure).unwrap();
        assert_eq!(same, spec);
        let end = lane.slots.run_in(&claim, &plan, spec).await;
        assert!(matches!(end, Err(Unserved::NotTried("none ready"))));
    }
}

/// One request of the largest form fits the wire, and both kernels' fit the slots' buffer.
#[test]
fn the_largest_account_request_fits_a_slot() {
    assert_eq!(canonical_bytes(None), 1 << 20);
    assert_eq!(wire_bytes(None), 4 << 20);
    for a in [Accounts::Init, Accounts::Library] {
        assert_eq!(canonical_bytes(Some(a)), a.canonical_bytes());
        assert!(2 * canonical_bytes(Some(a)) < wire_bytes(Some(a)) as u64);
        assert!(a.export_bytes() <= a.canonical_bytes());
    }
    let share = (MAX_WIRE_BYTES + qed_verify::slot::frame::MAX_FRAME) as u64;
    assert!(2 * share <= crate::slots::INPUT_BUFFER_BYTES);
}

pub(super) fn configured(
    app: &crate::app::App,
    serving: &Serving,
    pods: Arc<steps::OneShotPods>,
    table: Option<&str>,
) -> anyhow::Result<Arc<dyn Kernels>> {
    let Ok(value) = std::env::var("QED_FC_WARM_IMPORTS") else {
        ensure!(
            !serving.account_checks(),
            "standalone checks require QED_FC_WARM_IMPORTS"
        );
        return Ok(Arc::new(NoSlots));
    };
    ensure!(
        serving.serves(FC),
        "resident FC checks require the mounted export profile"
    );
    let imports = allowed_closures(&value)?;
    let slots = app
        .kube
        .as_ref()
        .and_then(|k| k.slots())
        .cloned()
        .context("missing FC slots")?;
    ensure!(
        slots.settings.environments.contains(FC)
            && slots.settings.cpu_secs == ke::KERNEL_CPU_SECONDS
            && (30..=120).contains(&slots.settings.wall_secs),
        "incompatible FC slot settings"
    );
    ensure!(
        serving
            .accounts()
            .is_none_or(|a| account_pool(&slots.settings, &imports, a)),
        "standalone checks need QED_SLOT_MAX of at least 2 (accounts-init-v1) or 8 \
         (accounts-library-v1), which also needs QED_SLOT_LIBRARY_MEMORY of at least 4Gi, \
         QED_SLOT_INPUT_MIB for the largest request, and \
         QED_FC_WARM_IMPORTS to name exactly the mode's import lists"
    );
    let lane = Lane {
        trial: serving.private_trial(FC) || serving.account_checks(),
        canonical: canonical_bytes(serving.accounts()),
        wire: wire_bytes(serving.accounts()),
        pair: Default::default(),
        slots,
        pods,
        imports,
    };
    if serving.account_checks() {
        // Someone waits for each of these checks, and no other path takes one: the pair is ready
        // before the first and stays so.
        for spec in lane.account_pair(table.context("missing FC table")?)? {
            lane.slots.keep(&spec);
        }
    }
    Ok(Arc::new(lane))
}

struct Lane {
    trial: bool,
    /// The most bytes of a canonical form that it takes.
    canonical: u64,
    /// The most bytes of one kernel's request ([`wire_bytes`]).
    wire: usize,
    // Do not let two attempts split the final ready pair.
    pair: tokio::sync::Mutex<()>,
    slots: Arc<Slots>,
    pods: Arc<steps::OneShotPods>,
    imports: Closures,
}

impl Lane {
    /// The pools that account checks take, both counted kernels for each import list, as
    /// [`Lane::plan`] makes them.
    fn account_pair(&self, table: &str) -> anyhow::Result<Vec<PoolSpec>> {
        let image = self.pods.images.get(FC).context("missing FC image")?;
        let kernels = self.pods.kernels.get(FC).context("missing FC kernels")?;
        ensure!(kernels.len() == 2, "expected two counted kernels");
        self.imports
            .iter()
            .flat_map(|imports| kernels.iter().map(move |k| (imports, k)))
            .map(|(imports, k)| Ok(self.pool(k, image, table, imports)?.1))
            .collect()
    }

    fn plan(&self, k: &KernelSpec, read: &Read) -> anyhow::Result<(Plan, PoolSpec)> {
        self.pool(
            k,
            &read.image,
            &read.name_table_sha256,
            super::imports::libraries(read),
        )
    }

    fn pool(
        &self,
        k: &KernelSpec,
        image: &String,
        table: &str,
        libraries: &[String],
    ) -> anyhow::Result<(Plan, PoolSpec)> {
        let bin = ke::command_of(k)?
            .argv
            .first()
            .context("missing export binary")?;
        let plan = Plan {
            role: RoleKind::Kernel,
            environment: FC.into(),
            step: format!("kernel:{}", k.name),
            kernel: k.name.clone(),
            argv: vec![bin.clone()],
            env: vec![],
            inputs: vec![],
        };
        let mut spec = self.slots.pool_of(&plan);
        ensure!(
            spec.image == self.pods.settings.image
                && spec.environment_image.as_ref() == Some(image)
                && self.pods.images.get(FC) == Some(image),
            "different resident images"
        );
        // Only configured names can enter a pod. A request may select an exact match.
        spec.closure = self
            .imports
            .get(libraries)
            .context("unconfigured resident closure")?
            .clone();
        spec.memory = self.slots.settings.memory_for(&spec.closure).to_owned();
        spec.resident_table = Some(table.to_owned());
        Ok((plan, spec))
    }

    async fn one(&self, j: &KernelJob<'_>, k: &KernelSpec, idx: u32) -> KernelRun {
        let name = format!("kernel:{}", k.name);
        let start = steps::now();
        j.observer
            .step_started(idx, &name, StepKind::Kernel, &[])
            .await;
        let mut run = steps::faulted(
            idx,
            &name,
            &start,
            "the warm checker did not finish, for lack of memory or for a fault of its own".into(),
        );
        if let Err(e) = self.check(j, k, &mut run).await {
            tracing::warn!(error=%e,"resident export attempt failed");
        }
        super::classify_step(&mut run, Duration::from_secs(j.limit.cpu_secs()));
        run.step.finished_at = steps::now();
        j.observer.step_finished(&run.step).await;
        run
    }

    async fn check(
        &self,
        j: &KernelJob<'_>,
        k: &KernelSpec,
        run: &mut KernelRun,
    ) -> anyhow::Result<()> {
        ensure!(
            j.limit == Limit::Check
                && j.request.environment == FC
                && self.imports.contains(super::imports::libraries(j.read))
                && j.fence.is_some(),
            "invalid resident lane"
        );
        let (mut plan, spec) = self.plan(k, j.read)?;
        let claim = SlotClaim {
            claim: j.claim.clone().context("missing job claim")?,
            fence: j.fence.clone(),
        };
        let shot = self
            .pods
            .input
            .one_shot(
                k,
                j.request,
                j.read,
                Duration::from_secs(j.limit.cpu_secs()),
            )
            .await
            .map_err(anyhow::Error::msg)?;
        ensure!(shot.stdin.len() <= self.wire, "resident request too large");
        let req: ke::KernelRequest = serde_json::from_slice(&shot.stdin)?;
        let verified_input = req.kernel_input(&ke::Pool {
            environment: FC.into(),
            image_digest: format!(
                "sha256:{}",
                qed_core::library_replay::image_sha256(&j.read.image).context("library digest")?
            ),
            name_table_sha256: j.read.name_table_sha256.clone(),
        })?;
        ensure!(
            verified_input.library_imports == spec.closure,
            "warm library closure differs"
        );
        let hash = verified_input.sha256;
        plan.inputs.push(PlanInput {
            name: "request".into(),
            source: PlanSource::Bytes(shot.stdin),
            template: false,
        });
        let served = self
            .slots
            .run_in(&claim, &plan, spec)
            .await
            .map_err(|_| anyhow::anyhow!("slot unavailable"))?;
        // Keep the ended lease on the fault step even if parsing fails. The
        // retry path voids every placement from the discarded attempt.
        run.step
            .outputs
            .insert("slot".into(), serde_json::to_value(&served.placement)?);
        ensure!(
            served.outputs.len() == 1 && served.outputs[0].0 == "outcome",
            "missing outcome"
        );
        let out: ke::Outcome = serde_json::from_slice(&served.outputs[0].1)?;
        ensure!(
            out.schema == ke::OUTCOME_SCHEMA
                && out.kernel == k.name
                && out.parser == ke::command_of(k)?.parser.id()
                && out.input_sha256.as_ref() == Some(&hash)
                && out.wall_ms == served.wall_ms
                && out.cpu_ms == served.cpu_ms
                && served.exit_code == Some(out.verdict.command_exit())
                && served.signal.is_none()
                && (matches!(
                    (out.verdict, out.exit_code),
                    (ke::Verdict::Accepted, Some(0)) | (ke::Verdict::Rejected, Some(10))
                ) && out.signal.is_none()
                    || out.verdict == ke::Verdict::KernelTimeLimit),
            "inconsistent kernel outcome"
        );
        let mut outputs = steps::outputs(k);
        outputs.append(&mut run.step.outputs);
        outputs.insert("input_sha256".into(), hash.into());
        run.slot = Some(served.placement.pool);
        let step = &mut run.step;
        step.command = plan.argv;
        step.sandbox = served.placement.sandbox;
        step.image = self.pods.settings.image.clone();
        step.wall_ms = served.wall_ms;
        step.cpu_ms = served.cpu_ms;
        step.exit_code = served.exit_code;
        step.peak_memory_bytes = out.peak_memory_bytes;
        step.reason.clear();
        step.outputs = outputs;
        run.ended = Ended {
            exit_code: served.exit_code,
            cpu_ms: served.cpu_ms,
            wall_ms: served.wall_ms,
            timed_out: out.verdict == ke::Verdict::KernelTimeLimit,
            fault: false,
        };
        Ok(())
    }
}

// The private lane already has an explicit owner list and exact pool list.
// Exercise every eligible trial request without increasing the ordinary slot sample.
fn selected(settings: &crate::slots::Settings, trial: bool, run: uuid::Uuid) -> bool {
    if trial {
        settings.on() && settings.environments.contains(FC)
    } else {
        settings.chosen(FC, &run.to_string())
    }
}

#[test]
fn trial_does_not_change_the_ordinary_sample_or_override_slots_off() {
    let mut settings = crate::slots::Settings::default();
    let run = uuid::Uuid::nil();
    settings.environments.insert(FC.into());
    assert!(!selected(&settings, true, run));
    settings.share = 1;
    let ordinary = settings.chosen(FC, &run.to_string());
    assert!(!ordinary);
    assert!(selected(&settings, true, run));
    assert_eq!(selected(&settings, false, run), ordinary);
    settings.environments.remove(FC);
    settings.environments.insert("v4.36.0-core".into());
    assert!(!selected(&settings, true, run));
}

#[async_trait]
impl Kernels for Lane {
    async fn ready(&self, _: &Request) -> bool {
        false
    }
    async fn ready_for(&self, req: &Request, read: &Read, run: uuid::Uuid) -> bool {
        self.pair_ready(req, read, run, Slots::demand_resident)
    }

    async fn still_ready_for(&self, req: &Request, read: &Read, run: uuid::Uuid) -> bool {
        self.pair_ready(req, read, run, Slots::resident_ready)
    }

    async fn run(&self, j: KernelJob<'_>) -> Attempted {
        let Some(kernels) = self.pods.kernels.get(FC) else {
            return Attempted::default();
        };
        let Ok(_pair) = self.pair.try_lock() else {
            return Attempted::default();
        };
        if kernels.len() != 2
            || !kernels.iter().all(|k| {
                self.plan(k, j.read)
                    .is_ok_and(|(_, spec)| self.slots.resident_ready(&spec))
            })
        {
            return Attempted::default();
        }
        let runs = kernels
            .iter()
            .enumerate()
            .map(|(i, k)| self.one(&j, k, j.first_idx + i as u32));
        futures::future::join_all(runs).await.into()
    }
}

impl Lane {
    /// Whether both kernels' pools have a slot for `read`, each asked with `ask`.
    fn pair_ready(
        &self,
        req: &Request,
        read: &Read,
        run: uuid::Uuid,
        ask: impl Fn(&Slots, &PoolSpec) -> bool,
    ) -> bool {
        if self.pair.try_lock().is_err()
            || req.environment != FC
            || !super::imports::matches(req, read)
            || !self.imports.contains(super::imports::libraries(read))
            || read.canonical_bytes > self.canonical
            || read
                .resolved
                .as_ref()
                .is_some_and(|r| r.wire.len() > self.wire)
            || !selected(&self.slots.settings, self.trial, run)
        {
            return false;
        }
        let Some(kernels) = self.pods.kernels.get(FC) else {
            return false;
        };
        let mut ready = kernels.len() == 2;
        for k in kernels {
            let Ok((_, spec)) = self.plan(k, read) else {
                return false;
            };
            ready &= ask(&self.slots, &spec);
        }
        ready
    }
}

#[test]
fn live_and_sealed_steps_agree() {
    use qed_core::run::StepVerdict;
    for (exit, ms, want) in [
        (0, 50, StepVerdict::Ok),
        (1, 50, StepVerdict::Rejected),
        (0, 30_000, StepVerdict::Fault),
        (124, 30_000, StepVerdict::Fault),
    ] {
        let mut r = steps::faulted(1, "kernel:lean", "", String::new());
        r.ended = Ended {
            exit_code: Some(exit),
            wall_ms: ms,
            ..Default::default()
        };
        for _ in 0..2 {
            super::classify_step(&mut r, Duration::from_secs(30));
            assert_eq!(r.step.verdict, want);
        }
    }
}

#[test]
fn only_complete_operator_lists_select_resident_pools() {
    let single = allowed_closures(r#"["Init","Mathlib"]"#).unwrap();
    let lists =
        allowed_closures(r#"[["Init","Mathlib"],["Init","FormalConjectures.ErdosProblems.«1»"]]"#)
            .unwrap();
    assert!(single.is_subset(&lists));
    assert_eq!(lists.len(), 2);
    assert!(!lists.contains(&vec!["Mathlib".to_owned(), "Init".to_owned()]));
    assert!(!lists.contains(&vec!["Init".to_owned()]));
    for bad in [
        r#"[]"#,
        r#"[[]]"#,
        r#"[["Init"],["Init"]]"#,
        r#"[["Init","Init"]]"#,
        r#"["Init",["Mathlib"]]"#,
        r#"[["Init"],["--pool"]]"#,
        r#"["../x"]"#,
    ] {
        assert!(allowed_closures(bad).is_err());
    }
    let many: Vec<_> = (0..513).map(|i| vec![format!("M{i}")]).collect();
    assert!(allowed_closures(&serde_json::to_string(&many).unwrap()).is_err());
    assert!(allowed_closures(&format!(r#"["{}"]"#, "M".repeat(16384))).is_err());
}
