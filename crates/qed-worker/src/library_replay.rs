//! The replay of a library image's own modules (ADR 0048), and the replay set a run in a library
//! environment names.
//!
//! At start-up the worker lists every module of each library image it mounts and binds it to the
//! counted kernels that would replay it ([`Identity`]). When `QED_LIBRARY_REPLAY` names one image,
//! a loop runs its roots, up to `QED_LIBRARY_REPLAY_RUNS` at once, each as a run of its own in the
//! cluster: a step pod per step, under gVisor, within the step limit and with the memory of the
//! root's attempt (`QED_LIBRARY_REPLAY_MEMORY`), with a run's room reserved in the leasing budget
//! for each. Each root ends in a record and a row (`pass`, `fail` or `fault`); a wait for room uses
//! no attempt. A root of several targets that runs out of memory or time is split into its halves
//! (ADR 0048, decision 8). While the replay is pending, verify jobs of that environment wait for it
//! without using an attempt. Once passing roots cover every module and none failed, the worker
//! seals a replay set. Every later run in that environment names it, and its declarations are
//! judged with its kernels.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use prometheus::{IntGaugeVec, Opts};
use qed_core::attestation::LibraryReplayRef;
use qed_core::db::library_replay as db;
use qed_core::library_replay::{
    LibraryReplaySet, Resource, RootEvidence, SET_SCHEMA, image_sha256, modules_sha256,
};
use qed_core::run::RunResult;
use qed_verify::env::Environment;
use qed_verify::library_replay::{
    Mode, ReplayKernels, Root, expand, halves, library_modules, split,
};
use qed_verify::pipeline::{Context, NoObserver};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::app::App;
use crate::config::{Environments, LibraryReplaySetting, ReplayTuning};

/// What a library image's replay is keyed by: the image, the kernels that replay it, and its
/// modules.
#[derive(Debug)]
pub struct Identity {
    pub environment: String,
    /// The image with its digest, as the environment's `images.environment`.
    pub image: String,
    pub image_sha256: String,
    pub kernels: ReplayKernels,
    pub kernels_sha256: String,
    pub modules: Vec<String>,
    pub modules_sha256: String,
}

impl Identity {
    fn of(env: &Environment, lean_githash: &str) -> Result<Identity, String> {
        let image = env
            .images
            .get("environment")
            .cloned()
            .ok_or_else(|| format!("{} has no library image", env.id))?;
        let digest = image_sha256(&image)
            .ok_or_else(|| format!("{} names its image without a digest", env.id))?
            .to_string();
        let kernels = ReplayKernels::of(env, lean_githash)?;
        let modules = library_modules(env)?;
        Ok(Identity {
            environment: env.id.clone(),
            image,
            image_sha256: digest,
            kernels_sha256: kernels.sha256(),
            kernels,
            modules_sha256: modules_sha256(&modules),
            modules,
        })
    }

    /// The set this replay seals, without its records.
    fn template(&self) -> LibraryReplaySet {
        LibraryReplaySet {
            schema: SET_SCHEMA.into(),
            environment: self.environment.clone(),
            image: self.image.clone(),
            kernel_profile: self.kernels.kernel_profile.clone(),
            kernels_sha256: self.kernels_sha256.clone(),
            kernels: self.kernels.binaries(),
            modules: self.modules.len() as u64,
            modules_sha256: self.modules_sha256.clone(),
            records: vec![],
        }
    }
}

/// The identity of every library environment the worker loaded. An image that cannot be listed,
/// or whose verifier cannot check a library's parts, has none: its runs name no replay and list
/// nothing, as before (ADR 0021).
pub fn identities(environments: &Environments) -> BTreeMap<String, Arc<Identity>> {
    let mut out = BTreeMap::new();
    for (env, reference, _) in environments.by_id.values() {
        if !env.images.contains_key("environment") {
            continue;
        }
        match Identity::of(env, &reference.lean_githash) {
            Ok(id) => {
                tracing::info!(environment = %env.id, modules = id.modules.len(),
                    kernels = %id.kernels_sha256, "library image listed for its replay");
                out.insert(env.id.clone(), Arc::new(id));
            }
            Err(error) => {
                tracing::warn!(environment = %env.id, %error,
                    "no library replay for this image; its runs name none and list nothing");
            }
        }
    }
    out
}

/// The replay `QED_LIBRARY_REPLAY` asks for: its image, its roots, how steps run them.
#[derive(Debug)]
pub struct Runtime {
    pub identity: Arc<Identity>,
    pub mode: Mode,
    pub modules_per_root: usize,
    pub tuning: ReplayTuning,
    /// The roots `split` plans, before any is split into its halves.
    pub plan: Vec<Root>,
    /// Verify jobs of the environment wait for the replay: roots are left, none failed or is
    /// stuck, no set is sealed, and a root ended within [`STALL`].
    pub pending: AtomicBool,
    /// Runs of room the job loops leave to the replay's roots.
    reserve: AtomicU32,
    /// A set covers the image; nothing is left to seal.
    pub sealed: AtomicBool,
    /// The roots, by name and modules, that this worker's tasks run now. The loop does not claim
    /// one of them again, though its lease ran out while its task still runs.
    mine: Arc<Mutex<BTreeSet<(String, String)>>>,
    /// When this worker's loop began, or last wrote a root's record. A replay has not stalled
    /// within [`STALL`] of it: a worker that starts after a long stop, or whose roots were claimed
    /// again (which clears their end), gives the replay six hours from then. A worker that starts
    /// while the plan is in use goes on with the plan's clock ([`clock_from`]).
    floor: Mutex<DateTime<Utc>>,
    /// The loop read the plan's clock under the key, before it first wrote the plan.
    clock_read: AtomicBool,
}

impl Runtime {
    /// The replay of the setting's image, when the worker loaded that image and can replay it.
    /// A setting it cannot follow is logged, and the worker verifies as before.
    pub fn load(
        setting: &LibraryReplaySetting,
        identities: &BTreeMap<String, Arc<Identity>>,
    ) -> Option<Arc<Runtime>> {
        let LibraryReplaySetting::On {
            environment,
            library_image,
            mode,
            modules_per_root,
            tuning,
        } = setting
        else {
            return None;
        };
        let Some(identity) = identities
            .get(environment)
            .filter(|id| id.image == *library_image)
        else {
            tracing::error!(%environment, %library_image,
                "QED_LIBRARY_REPLAY names an image this worker cannot replay; nothing is replayed");
            return None;
        };
        let plan = split(&identity.modules, *modules_per_root);
        LazyLock::force(&STUCK);
        LazyLock::force(&PENDING_SECONDS);
        tracing::info!(%environment, roots = plan.len(), modules = identity.modules.len(),
            mode = mode.as_str(), runs = tuning.runs, memory = ?tuning.memory,
            "library replay planned");
        Some(Arc::new(Runtime {
            identity: identity.clone(),
            mode: *mode,
            modules_per_root: *modules_per_root,
            tuning: tuning.clone(),
            plan,
            pending: AtomicBool::new(true),
            // Until the loop first looks, as much room as it may use.
            reserve: AtomicU32::new(tuning.runs),
            sealed: AtomicBool::new(false),
            mine: Default::default(),
            floor: Mutex::new(Utc::now()),
            clock_read: AtomicBool::new(false),
        }))
    }

    /// A replay of `env`'s library image with roots left, for tests of what it holds. It keeps one
    /// run of room until [`Runtime::roots_done`].
    #[cfg(test)]
    pub(crate) fn pending_for(env: &Environment) -> Arc<Runtime> {
        let image = env.images.get("environment").cloned().unwrap_or_default();
        Arc::new(Runtime {
            identity: Arc::new(Identity {
                environment: env.id.clone(),
                image,
                image_sha256: String::new(),
                kernels: ReplayKernels {
                    schema: String::new(),
                    rules: 0,
                    kernel_profile: String::new(),
                    toolchain: String::new(),
                    lean_githash: String::new(),
                    module_check_sha256: String::new(),
                    kernels: vec![],
                },
                kernels_sha256: String::new(),
                modules: vec![],
                modules_sha256: String::new(),
            }),
            mode: Mode::PerModule,
            modules_per_root: 1,
            tuning: ReplayTuning::default(),
            plan: vec![],
            pending: AtomicBool::new(true),
            reserve: AtomicU32::new(1),
            sealed: AtomicBool::new(false),
            mine: Default::default(),
            floor: Mutex::new(Utc::now()),
            clock_read: AtomicBool::new(false),
        })
    }

    /// Runs of room the job loops leave to the replay: one for each root that runs or could run
    /// now, up to `QED_LIBRARY_REPLAY_RUNS`. None once a set is sealed or a root failed, and none
    /// while every root left waits out the backoff after a fault. While the replay has stalled,
    /// only the roots that run now hold room.
    pub fn reserved(&self) -> u32 {
        self.reserve.load(Ordering::SeqCst)
    }

    /// As the loop leaves a replay whose roots are done: it holds no job and keeps no room.
    #[cfg(test)]
    pub(crate) fn roots_done(&self) {
        self.reserve.store(0, Ordering::SeqCst);
        self.pending.store(false, Ordering::SeqCst);
    }

    /// Whether a verify job in `env` waits for this replay: `env` takes its compiled modules from
    /// the image, and the replay is pending ([`Runtime::pending`]). A run there now would name no
    /// replay and list nothing, so the queue leaves the room to the replay's roots.
    pub fn holds(&self, env: &Environment) -> bool {
        self.pending.load(Ordering::SeqCst)
            && env.id == self.identity.environment
            && env.images.get("environment") == Some(&self.identity.image)
    }
}

/// The replay set a run in `env` names: the first set sealed for the image the run mounts, the
/// kernels it runs and the modules the image holds. `None` when there is none, or the database
/// cannot be read: the run then lists nothing.
pub async fn named_set(app: &App, env: &Environment) -> Option<LibraryReplayRef> {
    let id = app.library_identities.get(&env.id)?;
    if env.images.get("environment") != Some(&id.image) {
        return None;
    }
    match db::current_set(
        &app.pool,
        &id.image_sha256,
        &id.kernels_sha256,
        &id.modules_sha256,
    )
    .await
    {
        Ok(set) => set.and_then(|s| s.reference().ok()),
        Err(error) => {
            tracing::warn!(environment = %env.id, %error,
                "the library replay set could not be read; the run names none");
            None
        }
    }
}

/// How long the loop waits when no root ended, and after an error.
const IDLE: Duration = Duration::from_secs(60);
const AFTER_ERROR: Duration = Duration::from_secs(30);
/// A plan written within this long is in use: its worker restarted, or another runs it.
const AWAY: Duration = Duration::from_secs(10 * 60);
/// How long a root the cluster had no room for waits before it is claimed again, the first time
/// since its last record. Each further wait doubles, up to `db::MAX_ROOM_WAIT_SECS`.
const ROOM_BACKOFF_SECS: i64 = 60;
/// A replay with roots left in which no root ended for this long has stalled: the verify jobs
/// held for it run without a set, and run with one again once a root ends.
pub const STALL: Duration = Duration::from_secs(6 * 3600);

static STUCK: LazyLock<IntGaugeVec> = LazyLock::new(|| {
    let gauge = IntGaugeVec::new(
        Opts::new(
            "qed_library_replay_stuck",
            "1 for each root of the library replay QED_LIBRARY_REPLAY names that faulted on each \
             of its attempts and cannot be split, or waits for an attempt with more memory than \
             this worker's may have: no set can be sealed under its key while it does",
        ),
        &["environment", "root"],
    )
    .expect("valid gauge");
    // Registration fails only for a duplicate name, a programming error the tests catch.
    let _ = crate::metrics::REGISTRY.register(Box::new(gauge.clone()));
    gauge
});

static PENDING_SECONDS: LazyLock<IntGaugeVec> = LazyLock::new(|| {
    let gauge = IntGaugeVec::new(
        Opts::new(
            "qed_library_replay_pending_seconds",
            "Seconds since the library replay QED_LIBRARY_REPLAY names began under its key, \
             while no set is sealed and no root failed; 0 otherwise",
        ),
        &["environment"],
    )
    .expect("valid gauge");
    let _ = crate::metrics::REGISTRY.register(Box::new(gauge.clone()));
    gauge
});

/// Run the replay's roots until `stop`, up to `QED_LIBRARY_REPLAY_RUNS` at once, each as a task of
/// its own. On `stop` no more roots are claimed and the loop waits for the running ones; on
/// `cancel` each running root is put back without using its attempt, as an interruption.
pub async fn replay_loop(
    app: Arc<App>,
    rt: Arc<Runtime>,
    mut stop: tokio::sync::watch::Receiver<bool>,
    cancel: tokio::sync::watch::Receiver<bool>,
) {
    let mut running: JoinSet<anyhow::Result<()>> = JoinSet::new();
    loop {
        if *stop.borrow() {
            break;
        }
        let delay = match claim_due(&app, &rt, running.len()).await {
            Ok(claimed) => {
                for c in claimed {
                    let (app, rt, cancel) = (app.clone(), rt.clone(), cancel.clone());
                    running.spawn(async move { run_claimed(&app, &rt, c, cancel).await });
                }
                IDLE
            }
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "the library replay loop failed; retrying");
                AFTER_ERROR
            }
        };
        tokio::select! {
            _ = stop.changed() => {}
            _ = tokio::time::sleep(delay) => {}
            Some(ended) = running.join_next(), if !running.is_empty() => root_ended(ended),
        }
    }
    // A root ends on its own or, on `cancel`, is put back. Dropping its task would leave its row
    // running until its lease ran out.
    while let Some(ended) = running.join_next().await {
        root_ended(ended);
    }
}

/// What a root's task ended with. A panic goes on up the replay loop, which stops the worker as
/// a panic in any of its loops does (`health::first_panic`): the root's row stays `running` until
/// its lease runs out, and the next worker takes it over as an interruption. Logging the panic
/// alone would leave the root claimed by a worker that never ends it.
fn root_ended(ended: Result<anyhow::Result<()>, tokio::task::JoinError>) {
    match ended {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::warn!(error = %format!("{error:#}"), "a library replay root did not finish")
        }
        Err(error) if error.is_panic() => {
            tracing::error!("a library replay root's task panicked; the worker stops");
            std::panic::resume_unwind(error.into_panic())
        }
        Err(error) => tracing::error!(%error, "a library replay root's task ended"),
    }
}

/// A task that is aborted when this is dropped: a root's lease renewal ends with the root's run,
/// however that ends, a panic included.
struct Renewal(tokio::task::JoinHandle<()>);

impl Drop for Renewal {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A root this worker claimed, to run.
pub(crate) struct Claimed {
    root: Root,
    run_id: Uuid,
    claim: db::Claim,
    _mine: Mine,
}

/// A root in [`Runtime::mine`] while its claim lives.
struct Mine {
    set: Arc<Mutex<BTreeSet<(String, String)>>>,
    key: (String, String),
}

impl Drop for Mine {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

/// Where a replay stands, as [`survey`] reads it from the rows.
#[derive(Debug, Default)]
struct Survey {
    /// The plan with every split root replaced by its halves.
    roots: Vec<Root>,
    /// Roots that may be claimed now, in the plan's order.
    due: Vec<Root>,
    /// Roots of several targets that faulted for want of memory or time, with why.
    to_split: Vec<(Root, String)>,
    /// Roots that faulted for want of memory on each of their attempts and cannot be split, now
    /// that an attempt may have more: with the memory their last attempt had, and why.
    to_reopen: Vec<(Root, u64, String)>,
    /// Roots that faulted for good and cannot be split, or wait for an attempt with more memory
    /// than this worker's may have ([`waits_for_memory`]): `{root, modules_sha256, why}`.
    stuck: Vec<serde_json::Value>,
    states: BTreeMap<&'static str, i64>,
    failed: bool,
    /// Roots that neither passed nor failed nor are stuck.
    left: usize,
    /// Roots left that run, wait for room, have no row yet, or may be claimed now.
    runnable: usize,
    /// Roots running under a lease that has not run out, this worker's or another's.
    live: usize,
    started_at: Option<DateTime<Utc>>,
    progress_at: Option<DateTime<Utc>>,
    /// When this worker's loop began or last wrote a record: the stall clock runs from no
    /// earlier.
    floor: Option<DateTime<Utc>>,
}

/// Why `row`, a fault of `root`, is split into the root's halves, or `None` when it is not: only
/// a root of several targets whose last attempt faulted for want of memory or time, and that has
/// no attempt left, had all the memory an attempt may have, or reached a time limit, which more
/// memory does not lift (ADR 0048, decision 8).
fn split_reason(root: &Root, row: &db::RootRow, tuning: &ReplayTuning) -> Option<String> {
    if row.outcome.state != "fault" || row.live {
        return None;
    }
    let [a, b] = halves(root)?;
    let evidence = RootEvidence::of(row.fault_record.as_ref()?)?;
    if !evidence.resource_fault() {
        return None;
    }
    let timed = evidence
        .steps
        .iter()
        .any(|s| s.resource == Some(Resource::Time));
    let most = evidence.memory_bytes.is_some_and(|m| m >= tuning.most());
    if !(row.attempts >= db::MAX_ATTEMPTS + row.reopened || most || timed) {
        return None;
    }
    let memory = evidence
        .memory_bytes
        .map(|m| format!(" with {} MiB", m >> 20))
        .unwrap_or_default();
    let what = match evidence.refused_memory_bytes {
        Some(m) => format!("found no room in the cluster for {} MiB", m >> 20),
        None if timed => format!("reached its time limit{memory}"),
        None => format!("ran out of memory{memory}"),
    };
    Some(format!(
        "{} {what} on attempt {}; split into {} ({} modules) and {} ({} modules)",
        root.root,
        row.attempts,
        a.root,
        a.modules.len(),
        b.root,
        b.modules.len()
    ))
}

/// The memory of `row`'s last attempt, and why the root gets one more attempt, or `None`: only a
/// fault with no attempt left that the worker does not split, whose last attempt faulted for want
/// of memory alone (out of memory, exit code 128, or no room in the cluster, never a time limit),
/// with less memory than an attempt may have now (ADR 0048, decision 11). Each such attempt asks
/// for the most (`ReplayTuning::memory_for`), so a root that faults again for want of memory is
/// stuck until the most rises again. One whose last record has no steps, as after an error on
/// QED's own side or a run abandoned after its interruptions ([`RootEvidence::of`]), or that
/// faulted otherwise, is not given another.
fn reopen_reason(root: &Root, row: &db::RootRow, tuning: &ReplayTuning) -> Option<(u64, String)> {
    if row.outcome.state != "fault" || row.live || row.attempts < db::MAX_ATTEMPTS + row.reopened {
        return None;
    }
    let evidence = RootEvidence::of(row.fault_record.as_ref()?)?;
    let memory = evidence.memory_bytes?;
    let timed = evidence
        .steps
        .iter()
        .any(|s| s.resource == Some(Resource::Time));
    if !evidence.resource_fault() || timed || memory >= tuning.most() {
        return None;
    }
    Some((
        memory,
        format!(
            "{} faulted for want of memory on attempt {} with {} MiB; an attempt may now have \
             {} MiB, so it runs once more",
            root.root,
            row.attempts,
            memory >> 20,
            tuning.most() >> 20
        ),
    ))
}

/// The memory of the attempt after which [`db::reopen`] gave `row` one more, when the root has
/// that attempt left and only a worker whose attempts may have more than that memory claims it
/// ([`db::claim`]), while this worker's may have no more than `most`, as after the most was
/// lowered again; `None` otherwise. Such a root is stuck for this worker: it holds no verify jobs
/// and keeps no room.
fn waits_for_memory(row: &db::RootRow, most: u64) -> Option<u64> {
    let from = u64::try_from(row.reopened_from_bytes?).ok()?;
    let last = db::MAX_ATTEMPTS + row.reopened;
    let (left, next) = match row.outcome.state.as_str() {
        "waiting" | "fault" => (row.attempts < last, row.attempts + 1),
        "running" if !row.live => {
            let keeps = row.interruptions < db::MAX_INTERRUPTIONS;
            (
                keeps || row.attempts < last,
                row.attempts + i32::from(!keeps),
            )
        }
        _ => return None,
    };
    (left && next > db::MAX_ATTEMPTS && from >= most).then_some(from)
}

/// Why `root`, a fault with no attempt left, stays a fault under its key.
fn stuck_reason(root: &Root, row: &db::RootRow) -> String {
    let evidence = row.fault_record.as_ref().and_then(RootEvidence::of);
    let memory = evidence
        .as_ref()
        .and_then(|e| e.memory_bytes)
        .map(|m| format!(", the last with {} MiB", m >> 20))
        .unwrap_or_default();
    let resource = evidence.as_ref().is_some_and(RootEvidence::resource_fault);
    let alone = if root.declares_nothing.is_some() {
        "it checks that one module declares nothing"
    } else if halves(root).is_some() && !resource {
        "it did not end for want of memory or time, so it is not split"
    } else if root.modules.len() == 1 {
        "its one module cannot be split"
    } else if root.targets.len() == 1 {
        "its one target replays every module under it, so it cannot be split"
    } else {
        "its targets do not divide its modules, so it cannot be split"
    };
    format!(
        "faulted on each of its {} attempts{memory}; {alone}",
        row.attempts
    )
}

/// Read where the replay stands from its rows and splits, under the plan.
fn survey(rt: &Runtime, rows: &[db::RootRow], splits: &BTreeSet<(String, String)>) -> Survey {
    let by_key: HashMap<(&str, &str), &db::RootRow> = rows
        .iter()
        .map(|r| {
            (
                (r.outcome.root.as_str(), r.outcome.modules_sha256.as_str()),
                r,
            )
        })
        .collect();
    let roots = expand(&rt.plan, splits);
    // The clock reads the rows of this plan only: its roots and the roots split into them. Rows of
    // another bound or mode under the same key are another plan's.
    let planned: BTreeSet<(String, String)> = roots
        .iter()
        .map(|r| (r.root.clone(), r.modules_sha256()))
        .chain(splits.iter().cloned())
        .collect();
    let ours: Vec<&db::RootRow> = rows
        .iter()
        .filter(|r| planned.contains(&(r.outcome.root.clone(), r.outcome.modules_sha256.clone())))
        .collect();
    let mut s = Survey {
        started_at: ours.iter().map(|r| r.created_at).min(),
        progress_at: ours.iter().filter_map(|r| r.finished_at).max(),
        // A fail under the key is final for every plan of it: `seal` refuses a set while one
        // exists, whichever bound or mode wrote it.
        failed: rows.iter().any(|r| r.outcome.state == "fail"),
        roots,
        ..Default::default()
    };
    for root in &s.roots {
        let sha = root.modules_sha256();
        let Some(r) = by_key.get(&(root.root.as_str(), sha.as_str())) else {
            *s.states.entry("planned").or_default() += 1;
            s.left += 1;
            s.runnable += 1;
            s.due.push(root.clone());
            continue;
        };
        let state: &'static str = match r.outcome.state.as_str() {
            "pass" => "pass",
            "fail" => "fail",
            "running" => "running",
            "waiting" => "waiting",
            _ => "fault",
        };
        *s.states.entry(state).or_default() += 1;
        if let Some(from) = waits_for_memory(r, rt.tuning.most()) {
            s.stuck.push(serde_json::json!({
                "root": root.root, "modules_sha256": sha,
                "why": format!(
                    "waits for an attempt with more than {} MiB, the memory of the attempt after \
                     which it got one more; an attempt of this worker may have {} MiB",
                    from >> 20,
                    rt.tuning.most() >> 20
                ),
            }));
            continue;
        }
        match state {
            "pass" => {}
            "fail" => s.failed = true,
            "running" | "waiting" => {
                s.left += 1;
                s.runnable += 1;
                if r.live {
                    s.live += 1;
                } else if r.claimable {
                    s.due.push(root.clone());
                }
            }
            _ => {
                if let Some(why) = split_reason(root, r, &rt.tuning) {
                    s.left += 1;
                    s.runnable += 1;
                    s.to_split.push((root.clone(), why));
                } else if r.claimable {
                    s.left += 1;
                    s.runnable += 1;
                    s.due.push(root.clone());
                } else if let Some((memory, why)) = reopen_reason(root, r, &rt.tuning) {
                    s.left += 1;
                    s.runnable += 1;
                    s.to_reopen.push((root.clone(), memory, why));
                } else if r.attempts >= db::MAX_ATTEMPTS + r.reopened {
                    s.stuck.push(serde_json::json!({
                        "root": root.root, "modules_sha256": sha, "why": stuck_reason(root, r),
                    }));
                } else {
                    // Waits out the backoff after a fault.
                    s.left += 1;
                }
            }
        }
    }
    s
}

/// Whether no root of the plan ended for [`STALL`]: since the last record, the plan's first row,
/// and this worker's start or last record.
fn idle(s: &Survey, now: DateTime<Utc>) -> bool {
    let stall = i64::try_from(STALL.as_secs()).unwrap_or(i64::MAX);
    s.progress_at
        .or(s.started_at)
        .max(s.floor)
        .is_some_and(|at| (now - at).num_seconds() > stall)
}

/// What the replay's state is: `sealed`, `failed`, `stuck`, `stalled` or `pending`.
fn state_of(s: &Survey, sealed: bool, now: DateTime<Utc>) -> &'static str {
    if sealed {
        "sealed"
    } else if s.failed {
        "failed"
    } else if !s.stuck.is_empty() {
        "stuck"
    } else if idle(s, now) {
        "stalled"
    } else {
        "pending"
    }
}

/// Where the stall clock of a worker that starts at `now` begins. Under the plan a worker wrote
/// within [`AWAY`] with the same settings, as before a restart or a release, it goes on from the
/// last root that ended, or the plan's first row: a worker's start gives the replay no six more
/// hours. After a longer stop, or under another plan, it begins at `now`.
fn clock_from(plan: Option<&db::PlanClock>, rt: &Runtime, now: DateTime<Utc>) -> DateTime<Utc> {
    let away = chrono::Duration::from_std(AWAY).unwrap_or(chrono::Duration::MAX);
    plan.filter(|p| {
        p.mode == rt.mode.as_str()
            && usize::try_from(p.modules_per_root).ok() == Some(rt.modules_per_root)
            && now - p.updated_at <= away
    })
    .and_then(|p| p.progress_at.or(p.started_at))
    .map_or(now, |at| at.min(now))
}

/// Runs of room the replay keeps, of `runs` at most: one for each root that runs or could run
/// now; none once sealed or failed. When no root ended for [`STALL`], stuck or not, as when a
/// step's memory finds no node, only the roots that run keep room and the queue gets the rest.
fn reserve_of(s: &Survey, sealed: bool, now: DateTime<Utc>, runs: usize) -> usize {
    if sealed || s.failed {
        0
    } else if idle(s, now) {
        s.live.min(runs)
    } else {
        s.runnable.min(runs)
    }
}

/// Look at the replay: seal what passed, split what ran out of memory or time, say where it
/// stands, and claim the roots that are due while fewer than `QED_LIBRARY_REPLAY_RUNS` run.
/// `busy` is how many roots this worker runs now. Returns the roots claimed, which the caller
/// runs with [`run_claimed`].
pub(crate) async fn claim_due(
    app: &App,
    rt: &Runtime,
    busy: usize,
) -> anyhow::Result<Vec<Claimed>> {
    let id = &rt.identity;
    let ended = db::end_abandoned(&app.pool, &id.image_sha256, &id.kernels_sha256).await?;
    if ended > 0 {
        tracing::warn!(environment = %id.environment, ended,
            "library replay roots a stopped worker left running are faults, or waiting under \
             their own kernels");
    }
    let sealed = seal(app, rt).await?;
    let mut rows = db::roots(
        &app.pool,
        &id.image_sha256,
        &id.kernels_sha256,
        rt.tuning.most(),
    )
    .await?;
    let mut splits = db::splits(&app.pool, &id.image_sha256, &id.kernels_sha256).await?;
    let mut s = survey(rt, &rows, &splits);
    if !rt.clock_read.load(Ordering::SeqCst) {
        let plan = db::plan_clock(&app.pool, &id.image_sha256, &id.kernels_sha256).await?;
        *rt.floor.lock().unwrap_or_else(|e| e.into_inner()) =
            clock_from(plan.as_ref(), rt, Utc::now());
        rt.clock_read.store(true, Ordering::SeqCst);
    }
    let floor = *rt.floor.lock().unwrap_or_else(|e| e.into_inner());
    s.floor = Some(floor);
    if !s.failed && !sealed && !(s.to_split.is_empty() && s.to_reopen.is_empty()) {
        for (root, memory, why) in &s.to_reopen {
            let given = db::reopen(
                &app.pool,
                &id.image_sha256,
                &id.kernels_sha256,
                &root.root,
                &root.modules_sha256(),
                *memory,
            )
            .await?;
            if given {
                tracing::warn!(environment = %id.environment, root = %root.root, %why,
                    "library replay root gets one more attempt with more memory");
            }
        }
        for (root, why) in &s.to_split {
            db::split(
                &app.pool,
                &id.image_sha256,
                &id.kernels_sha256,
                &root.root,
                &root.modules_sha256(),
                why,
            )
            .await?;
            tracing::warn!(environment = %id.environment, root = %root.root, %why,
                "library replay root split into its halves");
        }
        rows = db::roots(
            &app.pool,
            &id.image_sha256,
            &id.kernels_sha256,
            rt.tuning.most(),
        )
        .await?;
        splits = db::splits(&app.pool, &id.image_sha256, &id.kernels_sha256).await?;
        s = survey(rt, &rows, &splits);
        s.floor = Some(floor);
    }
    let now = Utc::now();
    let state = state_of(&s, sealed, now);
    let holding = state == "pending";
    let runs = rt.tuning.runs as usize;
    let reserve = reserve_of(&s, sealed, now, runs);
    rt.reserve.store(reserve as u32, Ordering::SeqCst);
    rt.pending.store(holding, Ordering::SeqCst);

    let states: Vec<(&str, i64)> = s.states.iter().map(|(k, v)| (*k, *v)).collect();
    crate::metrics::library_replay(&id.environment, &states, sealed);
    STUCK.reset();
    for stuck in &s.stuck {
        if let Some(root) = stuck["root"].as_str() {
            STUCK.with_label_values(&[&id.environment, root]).set(1);
        }
    }
    let pending_secs = match (state, s.started_at) {
        ("pending" | "stalled" | "stuck", Some(at)) => (now - at).num_seconds().max(0),
        _ => 0,
    };
    PENDING_SECONDS
        .with_label_values(&[&id.environment])
        .set(pending_secs);
    let to_i32 = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
    // What the status shows; the replay goes on without it.
    let written = db::write_plan(
        &app.pool,
        &db::Plan {
            image_sha256: &id.image_sha256,
            kernels_sha256: &id.kernels_sha256,
            environment_id: &id.environment,
            mode: rt.mode.as_str(),
            modules_per_root: to_i32(rt.modules_per_root),
            runs: to_i32(runs),
            memory_bytes: rt
                .tuning
                .memory
                .iter()
                .map(|m| i64::try_from(*m).unwrap_or(i64::MAX))
                .collect(),
            modules: to_i32(id.modules.len()),
            roots: to_i32(s.roots.len()),
            split: to_i32(splits.len()),
            left_roots: to_i32(s.left),
            stuck: serde_json::Value::Array(s.stuck.clone()),
            state,
            started_at: s.started_at,
            progress_at: s.progress_at,
        },
    )
    .await;
    if let Err(error) = written {
        tracing::warn!(environment = %id.environment, error = %format!("{error:#}"),
            "the library replay's plan could not be written for the status");
    }

    match state {
        "failed" if !rows.is_empty() => tracing::error!(environment = %id.environment,
            "a root of the library replay failed; no run in this image lists, and no more roots run"),
        "stuck" => tracing::error!(environment = %id.environment, stuck = ?s.stuck,
            "a root of the library replay faulted on each of its attempts and cannot be split, or \
             waits for an attempt with more memory than this worker's may have; no set can be \
             sealed under this key while it does, the verify jobs held for the replay run without \
             one, and the other roots still run"),
        "stalled" => tracing::warn!(environment = %id.environment,
            progress = ?s.progress_at.or(s.started_at),
            "no root of the library replay ended for six hours; the verify jobs held for it run \
             without a set"),
        _ => {}
    }
    if !holding {
        // Sealed, failed, stuck, stalled, or nothing left: the held verify jobs run now.
        let due = db::release_holds(&app.pool, None).await?;
        if due > 0 {
            tracing::info!(environment = %id.environment, due, state,
                "verify jobs held for the library replay are due");
        }
    }
    if sealed || s.failed {
        return Ok(vec![]);
    }
    let busy = busy.max(rt.mine.lock().unwrap_or_else(|e| e.into_inner()).len());
    let mut free = runs.saturating_sub(s.live.max(busy));
    let mut claimed = Vec::new();
    for root in s.due {
        if free == 0 {
            break;
        }
        let sha = root.modules_sha256();
        let key = (root.root.clone(), sha.clone());
        if rt
            .mine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&key)
        {
            // Its lease ran out while this worker's task still runs it.
            continue;
        }
        let run_id = Uuid::new_v4();
        let row = db::Root {
            image_sha256: &id.image_sha256,
            kernels_sha256: &id.kernels_sha256,
            root: &root.root,
            modules_sha256: &sha,
            environment_id: &id.environment,
            kernel_profile: &id.kernels.kernel_profile,
            modules: &root.modules,
            mode: rt.mode.as_str(),
        };
        let lease = app.config.lease_secs;
        let most = rt.tuning.most();
        let claim =
            match db::claim(&app.pool, &row, run_id, &app.config.worker_id, lease, most).await {
                Ok(Some(claim)) => claim,
                Ok(None) => continue,
                // The roots claimed so far run: dropped, each would wait for its lease to run out.
                Err(error) if !claimed.is_empty() => {
                    tracing::warn!(environment = %id.environment, root = %root.root,
                    error = %format!("{error:#}"), "a library replay root could not be claimed");
                    break;
                }
                Err(error) => return Err(error),
            };
        // A running row is claimable only once its worker stopped renewing the lease.
        if rows.iter().any(|r| {
            r.outcome.root == root.root
                && r.outcome.modules_sha256 == sha
                && r.outcome.state == "running"
        }) {
            tracing::warn!(environment = %id.environment, root = %root.root,
                attempt = claim.attempt, interruptions = claim.interruptions,
                "library replay root taken over from a worker that stopped");
        }
        tracing::info!(environment = %id.environment, root = %root.root, attempt = claim.attempt,
            memory = rt.tuning.memory_for(claim.attempt), modules = root.modules.len(),
            run = %run_id, "library replay root claimed");
        rt.mine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone());
        claimed.push(Claimed {
            root,
            run_id,
            claim,
            _mine: Mine {
                set: rt.mine.clone(),
                key,
            },
        });
        free -= 1;
    }
    Ok(claimed)
}

/// Seal and store the replay set once passing roots cover the image. Returns whether one exists.
async fn seal(app: &App, rt: &Runtime) -> anyhow::Result<bool> {
    if rt.sealed.load(Ordering::SeqCst) {
        return Ok(true);
    }
    let id = &rt.identity;
    let Some(db::Sealed { set, first }) =
        db::seal(&app.pool, &id.template(), &id.image_sha256, &id.modules).await?
    else {
        return Ok(false);
    };
    app.blobs.put(qed_core::canonical::to_vec_of(&set)?).await?;
    rt.reserve.store(0, Ordering::SeqCst);
    rt.pending.store(false, Ordering::SeqCst);
    rt.sealed.store(true, Ordering::SeqCst);
    tracing::info!(environment = %id.environment, set = %set.sha256()?, first,
        roots = set.records.len(), "library replay set sealed; runs in this image can list");
    Ok(true)
}

/// Run a claimed root to its end.
pub(crate) async fn run_claimed(
    app: &App,
    rt: &Runtime,
    c: Claimed,
    cancel: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<()> {
    run_root(app, rt, &c.root, c.run_id, c.claim, cancel).await
}

/// Run one claimed root and write its row: its record, a wait for room, or nothing when the lease
/// was lost. Its steps ask for the memory of its attempt (`QED_LIBRARY_REPLAY_MEMORY`).
async fn run_root(
    app: &App,
    rt: &Runtime,
    root: &Root,
    run_id: Uuid,
    claim: db::Claim,
    mut cancel: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let id = &rt.identity;
    let worker = app.config.worker_id.clone();
    let (env, reference, reference_sha256) = app
        .environments
        .by_id
        .get(&id.environment)
        .ok_or_else(|| anyhow::anyhow!("environment {} is not loaded", id.environment))?;
    let work_dir =
        crate::verify::WorkDir::create(app.config.work_root.join(format!("qed-run-{run_id}")))?;
    let lost = Arc::new(AtomicBool::new(false));
    let renewal = Renewal({
        let pool = app.pool.clone();
        let worker = worker.clone();
        let lease = app.config.lease_secs;
        let lost = lost.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs((lease / 3).max(1) as u64)).await;
                match db::heartbeat(&pool, run_id, &worker, lease).await {
                    Ok(true) => {}
                    Ok(false) => {
                        lost.store(true, Ordering::SeqCst);
                        break;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "library replay lease renewal failed; retrying")
                    }
                }
            }
        })
    });
    let executor = crate::room::Watched::new(app.executor.as_ref());
    let ctx = Context {
        env,
        reference,
        reference_sha256: reference_sha256.clone(),
        executor: &executor,
        blobs: app.blobs.as_ref(),
        observer: &NoObserver,
        work: work_dir.path().to_path_buf(),
        run_id: run_id.to_string(),
        runner: "qed".into(),
        operated_by: "qed".into(),
        keep_exports_up_to: 0,
        limits: Default::default(),
        allow_shared_module_replay: rt.mode == Mode::Shared,
        replay_memory_canary: false,
        stage_codec_canary: false,
        comparator_derive_canary: false,
        warm_placement_canary: false,
        pair_readers_prestage_canary: false,
        modules: None,
        library_replay: None,
        analyzer: &app.analyzer,
    };
    let memory = rt.tuning.memory_for(claim.attempt);
    let ran = tokio::select! {
        r = qed_verify::pipeline::run_library_root(&ctx, root, &id.kernels_sha256, memory) => Some(r),
        _ = cancel.changed() => None,
    };
    drop(renewal);
    app.executor.finish(work_dir.path()).await;
    let Some(ran) = ran else {
        db::put_back_stopped(&app.pool, run_id, &worker, "the worker stopped").await?;
        return Ok(());
    };
    if let Some(refusal) = executor.refused() {
        let why = format!("waiting for room in QED's cluster: {}", refusal.why);
        tracing::info!(root = %root.root, %why, "library replay root waits for room");
        if refusal.retry_memory.is_none() {
            db::put_back(&app.pool, run_id, &worker, &why, ROOM_BACKOFF_SECS).await?;
            return Ok(());
        }
        // A step that asked for more than the step memory, its attempt's memory or a run once
        // more after it used all of the step memory, found no node with that much free. No node
        // may ever have that much, so the wait counts as an interruption. With none
        // left the run ends with its record, a fault for want of memory, which uses the attempt
        // and may split the root (ADR 0048, decisions 4 and 8).
        if db::put_back_interrupted(&app.pool, run_id, &worker, &why, ROOM_BACKOFF_SECS).await? {
            return Ok(());
        }
    }
    // A refusal with interruptions left returned above, so one here ends the attempt.
    let refused = executor.refused().filter(|r| r.retry_memory.is_some());
    if lost.load(Ordering::SeqCst) {
        anyhow::bail!("the library replay root's lease was lost; another worker has it");
    }
    let (state, reason, record) = match ran {
        Ok(mut record) => {
            record.attempt = u32::try_from(claim.attempt).ok();
            record.interruptions = u32::try_from(claim.interruptions).ok();
            if let Some(r) = &refused {
                record.refused_memory_bytes = r.retry_memory;
                // The steps the refusal ended: each says it could not be run, with the refusal.
                record.refused_steps = record
                    .steps
                    .iter()
                    .filter(|s| {
                        s.verdict == qed_core::run::StepVerdict::Fault && s.reason.contains(&r.why)
                    })
                    .map(|s| s.name.clone())
                    .collect();
            }
            let state = match record.result {
                RunResult::Pass => "pass",
                RunResult::Fail => "fail",
                RunResult::Fault => "fault",
            };
            (state, record.reason.clone(), serde_json::to_value(&record)?)
        }
        // QED's own side could not finish the root: no verdict, recorded as a fault.
        Err(error) => {
            let reason = format!("QED could not finish the root: {error:#}");
            let record = serde_json::json!({
                "schema": "qed.library-replay-error/v1", "environment": id.environment,
                "root": root.root, "modules_sha256": root.modules_sha256(), "reason": reason,
            });
            ("fault", reason, record)
        }
    };
    let bytes = qed_core::canonical::to_vec_of(&record)?;
    let sha = qed_core::sha256_hex(&bytes);
    app.blobs.put(bytes).await?;
    if !db::finish(&app.pool, run_id, &worker, state, &reason, &sha, &record).await? {
        anyhow::bail!("the library replay root's lease was lost before its record was written");
    }
    *rt.floor.lock().unwrap_or_else(|e| e.into_inner()) = Utc::now();
    tracing::info!(environment = %id.environment, root = %root.root, result = state, %reason,
        memory, record = %sha, "library replay root recorded");
    Ok(())
}

#[cfg(test)]
mod tests;
