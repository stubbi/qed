//! The replay of a library image's own modules (ADR 0048), and the replay set a run in a library
//! environment names.
//!
//! At start-up the worker lists every module of each library image it mounts and binds it to the
//! counted kernels that would replay it ([`Identity`]). When `QED_LIBRARY_REPLAY` names one image,
//! a loop runs its roots one at a time, each as a run of its own in the cluster: a step pod per
//! step, under gVisor, within the step limit and the step memory, with the run's room reserved in
//! the leasing budget. Each root ends in a record and a row (`pass`, `fail` or `fault`); a wait for
//! room uses no attempt. Until the replay ends, verify jobs of that environment wait for it
//! without using an attempt. Once passing roots cover every module and none failed, the worker
//! seals a replay set. Every later run in that environment names it, and its declarations are
//! judged with its kernels.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use qed_core::attestation::LibraryReplayRef;
use qed_core::db::library_replay as db;
use qed_core::library_replay::{LibraryReplaySet, SET_SCHEMA, image_sha256, modules_sha256};
use qed_core::run::RunResult;
use qed_verify::env::Environment;
use qed_verify::library_replay::{Mode, ReplayKernels, Root, library_modules, split};
use qed_verify::pipeline::{Context, NoObserver};
use uuid::Uuid;

use crate::app::App;
use crate::config::{Environments, LibraryReplaySetting};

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
    pub plan: Vec<Root>,
    /// A root is left to run or running: the job loops leave one run's room for it.
    pub pending: AtomicBool,
    /// A set covers the image; nothing is left to seal.
    pub sealed: AtomicBool,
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
        tracing::info!(%environment, roots = plan.len(), modules = identity.modules.len(),
            mode = mode.as_str(), "library replay planned");
        Some(Arc::new(Runtime {
            identity: identity.clone(),
            mode: *mode,
            plan,
            pending: AtomicBool::new(true),
            sealed: AtomicBool::new(false),
        }))
    }

    /// A replay of `env`'s library image with roots left, for tests of what it holds.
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
            plan: vec![],
            pending: AtomicBool::new(true),
            sealed: AtomicBool::new(false),
        })
    }

    /// Run-room the job loops leave for the replay: one run while a root is left.
    pub fn reserved(&self) -> u32 {
        u32::from(self.pending.load(Ordering::SeqCst))
    }

    /// Whether a verify job in `env` waits for this replay: `env` takes its compiled modules from
    /// the image, and roots are left with none failed and no set sealed. A run there now would
    /// name no replay and list nothing, so the queue leaves the room to the replay's roots.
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

/// How long the loop waits when nothing is left to claim, and after an error.
const IDLE: Duration = Duration::from_secs(60);
const AFTER_ERROR: Duration = Duration::from_secs(30);
/// How long a root the cluster had no room for waits before it is claimed again.
const ROOM_BACKOFF_SECS: i64 = 60;

/// Run the replay's roots one at a time until `stop`. On `cancel` a running root is put back
/// without using its attempt, as an interruption.
pub async fn replay_loop(
    app: Arc<App>,
    rt: Arc<Runtime>,
    mut stop: tokio::sync::watch::Receiver<bool>,
    cancel: tokio::sync::watch::Receiver<bool>,
) {
    loop {
        if *stop.borrow() {
            return;
        }
        let delay = match next(&app, &rt, cancel.clone()).await {
            Ok(true) => Duration::ZERO,
            Ok(false) => IDLE,
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "the library replay loop failed; retrying");
                AFTER_ERROR
            }
        };
        tokio::select! {
            _ = stop.changed() => {}
            _ = tokio::time::sleep(delay) => {}
        }
    }
}

/// Seal what passed, then claim and run the next root that is due. Returns whether one ran.
async fn next(
    app: &App,
    rt: &Runtime,
    cancel: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<bool> {
    let id = &rt.identity;
    let ended = db::end_abandoned(&app.pool, &id.image_sha256, &id.kernels_sha256).await?;
    if ended > 0 {
        tracing::warn!(environment = %id.environment, ended,
            "library replay roots a stopped worker left running are faults, or waiting under \
             their own kernels");
    }
    let rows = db::roots(&app.pool, &id.image_sha256, &id.kernels_sha256).await?;
    let sealed = seal(app, rt).await?;
    let by_key: HashMap<(&str, &str), &db::RootRow> = rows
        .iter()
        .map(|r| {
            (
                (r.outcome.root.as_str(), r.outcome.modules_sha256.as_str()),
                r,
            )
        })
        .collect();
    let mut states: Vec<(&str, i64)> = Vec::new();
    let failed = rows.iter().any(|r| r.outcome.state == "fail");
    let mut due = Vec::new();
    let mut left = false;
    // A planned root that faulted on each of its attempts: no set can cover this plan.
    let mut stuck = None;
    for root in &rt.plan {
        let sha = root.modules_sha256();
        match by_key.get(&(root.root.as_str(), sha.as_str())) {
            None => {
                states.push(("planned", 1));
                left = true;
                due.push((root, sha));
            }
            Some(r) => {
                states.push((r.outcome.state.as_str(), 1));
                match r.outcome.state.as_str() {
                    "pass" | "fail" => {}
                    "fault" if r.attempts >= db::MAX_ATTEMPTS && !r.claimable => {
                        stuck.get_or_insert(root.root.as_str());
                    }
                    _ => {
                        left = true;
                        if r.claimable {
                            due.push((root, sha));
                        }
                    }
                }
            }
        }
    }
    crate::metrics::library_replay(&id.environment, &states, sealed);
    // A rejected root, or one that faulted on each attempt, means no set covers this plan and no
    // run in the image lists: the rest would cost hours for nothing, and would keep the queue
    // waiting for a set that cannot come.
    let left = left && !failed && stuck.is_none() && !sealed;
    rt.pending.store(left, Ordering::SeqCst);
    if failed && !rows.is_empty() {
        tracing::error!(environment = %id.environment,
            "a root of the library replay failed; no run in this image lists, and no more roots run");
    } else if let Some(root) = stuck.filter(|_| !sealed) {
        tracing::error!(environment = %id.environment, %root,
            "a root of the library replay faulted on each of its attempts; no set can be sealed, no \
             more roots run, and the verify jobs held for the replay run without one");
    }
    if !left {
        // Sealed, failed, stuck on a fault, or nothing left that could run: the held verify jobs
        // run now.
        let due = db::release_holds(&app.pool, None).await?;
        if due > 0 {
            tracing::info!(environment = %id.environment, due,
                "verify jobs held for the library replay are due");
        }
        return Ok(false);
    }
    for (root, sha) in due {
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
        if let Some(claim) = db::claim(
            &app.pool,
            &row,
            run_id,
            &app.config.worker_id,
            lease,
            app.adopt_secs(),
        )
        .await?
        {
            let attempt = claim.attempt;
            // Under the run of the worker that stopped, when it is taken up (ADR 0053).
            let run_id = claim.run_id;
            // A running row is claimable only once its worker stopped renewing the lease.
            if by_key
                .get(&(root.root.as_str(), sha.as_str()))
                .is_some_and(|r| r.outcome.state == "running")
            {
                tracing::warn!(environment = %id.environment, root = %root.root, attempt,
                    interruptions = claim.interruptions,
                    "library replay root taken over from a worker that stopped");
            }
            tracing::info!(environment = %id.environment, root = %root.root, attempt,
                modules = root.modules.len(), run = %run_id, "library replay root claimed");
            run_root(app, rt, root, run_id, claim, cancel).await?;
            seal(app, rt).await?;
            return Ok(true);
        }
    }
    Ok(false)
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
    rt.pending.store(false, Ordering::SeqCst);
    rt.sealed.store(true, Ordering::SeqCst);
    tracing::info!(environment = %id.environment, set = %set.sha256()?, first,
        roots = set.records.len(), "library replay set sealed; runs in this image can list");
    Ok(true)
}

/// Run one claimed root and write its row: its record, a wait for room, or nothing when the lease
/// was lost.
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
    let fence = crate::kube::Fence::new(app.config.lease_secs);
    if let Some(k) = &app.kube {
        k.fence(work_dir.path(), fence.clone());
    }
    let hb = {
        let pool = app.pool.clone();
        let worker = worker.clone();
        let lease = app.config.lease_secs;
        let lost = lost.clone();
        let fence = fence.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs((lease / 3).max(1) as u64)).await;
                let sent = std::time::Instant::now();
                match db::heartbeat(&pool, run_id, &worker, lease).await {
                    Ok(true) => fence.renewed(sent),
                    Ok(false) => {
                        fence.revoke();
                        lost.store(true, Ordering::SeqCst);
                        break;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "library replay lease renewal failed; retrying")
                    }
                }
            }
        })
    };
    // A root taken up from a stopped worker adopts the step Jobs it left (ADR 0053). When they
    // cannot be read, the root goes back to run under a run of its own.
    if claim.resumes > 0
        && let Some(k) = &app.kube
    {
        match k
            .adopt(
                work_dir.path(),
                u32::try_from(claim.resumes).unwrap_or(u32::MAX),
            )
            .await
        {
            Ok(adopted) => {
                crate::metrics::runs_taken_up("resumed", 1);
                tracing::info!(root = %root.root, run = %run_id, resumes = claim.resumes,
                    kept = adopted.kept, removed = adopted.removed,
                    "library replay root taken up with the Jobs its worker left");
            }
            Err(error) => {
                hb.abort();
                fence.revoke();
                tracing::warn!(root = %root.root, run = %run_id, error = %format!("{error:#}"),
                    "the Jobs a stopped worker left cannot be adopted; the root goes back");
                db::put_back_stopped(
                    &app.pool,
                    run_id,
                    &worker,
                    "its Jobs could not be adopted",
                    0,
                )
                .await?;
                return Ok(());
            }
        }
    }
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
    };
    let ran = tokio::select! {
        r = qed_verify::pipeline::run_library_root(&ctx, root, &id.kernels_sha256) => Some(r),
        _ = cancel.changed() => None,
    };
    hb.abort();
    let Some(ran) = ran else {
        // The next worker may take the root up with the Jobs it has in the cluster (ADR 0053).
        let adopt_secs = app.adopt_secs();
        fence.revoke();
        if adopt_secs == 0 {
            app.executor.finish(work_dir.path()).await;
        }
        db::put_back_stopped(&app.pool, run_id, &worker, "the worker stopped", adopt_secs).await?;
        return Ok(());
    };
    app.executor.finish(work_dir.path()).await;
    if let Some(refusal) = executor.refused() {
        let why = format!("waiting for room in QED's cluster: {}", refusal.why);
        tracing::info!(root = %root.root, %why, "library replay root waits for room");
        if refusal.retry_memory.is_none() {
            db::put_back(&app.pool, run_id, &worker, &why, ROOM_BACKOFF_SECS).await?;
            return Ok(());
        }
        // A step that ran out of the step memory found no room to run again with more. The root
        // would repeat that each time, so the wait counts as an interruption. With none left the
        // run ends with its record, a fault, which uses the attempt.
        if db::put_back_interrupted(&app.pool, run_id, &worker, &why, ROOM_BACKOFF_SECS).await? {
            return Ok(());
        }
    }
    if lost.load(Ordering::SeqCst) {
        anyhow::bail!("the library replay root's lease was lost; another worker has it");
    }
    let (state, reason, record) = match ran {
        Ok(mut record) => {
            record.attempt = u32::try_from(claim.attempt).ok();
            record.interruptions = u32::try_from(claim.interruptions).ok();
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
    tracing::info!(environment = %id.environment, root = %root.root, result = state, %reason,
        record = %sha, "library replay root recorded");
    Ok(())
}

#[cfg(test)]
mod tests;
