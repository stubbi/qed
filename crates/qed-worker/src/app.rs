//! The worker's adapters, chosen once at start-up, and its loops.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use qed_core::blob::{BlobStore, LocalBlobStore, S3BlobStore};
use qed_core::db::jobs;
use qed_core::log::LogSigner;
use qed_core::rekor::{HttpRekor, MemoryLog, TransparencyLog};
use qed_verify::local::Sandbox;
use qed_verify::pipeline::{Executor, LocalExecutor};
use sqlx::PgPool;
use tokio::task::{JoinError, JoinSet};

use crate::config::{Blobs, Config, Environments, LogKey};

pub struct App {
    /// Production claims require a recent, successful route publication.
    pub route_lease: Option<std::sync::Mutex<Option<std::time::Instant>>>,
    pub pool: PgPool,
    pub config: Config,
    pub environments: Environments,
    pub executor: Arc<dyn Executor>,
    /// The Kubernetes executor, when steps run as Jobs: the housekeeping loop reaps what dead runs
    /// left in the cluster.
    pub kube: Option<Arc<crate::kube::KubeExecutor>>,
    pub blobs: Arc<dyn BlobStore>,
    pub signer: Option<LogSigner>,
    pub rekor: Option<Arc<dyn TransparencyLog>>,
    /// Qualified immutable public package storage and exact source policy.
    pub registry_packages: Option<crate::registry_packages::RegistryRuntime>,
    /// Members of pair groups sent to run alone and not yet back in the queue (ADR 0046).
    pub sent_alone: crate::pair_group::SentAlone,
    /// Where a pair's exports are parsed: children of this binary, so that what a parse used goes
    /// back to the operating system (`QED_ANALYSIS`).
    pub analyzer: Arc<qed_verify::pipeline::Analyzer>,
}

impl App {
    pub(crate) fn verifier_paused(&self) -> bool {
        self.kube.as_ref().is_some_and(|k| k.verifier_paused())
            || self.route_lease.as_ref().is_some_and(|lease| {
                lease
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_none_or(|deadline| std::time::Instant::now() >= deadline)
            })
    }

    /// How long a run of a stopped worker may be taken up by the next one (`QED_ADOPT_SECS`, ADR
    /// 0053); 0 when this worker does not adopt step Jobs, which only the Kubernetes executor does.
    pub fn adopt_secs(&self) -> i64 {
        if self.kube.is_some() {
            self.config.adopt_secs
        } else {
            0
        }
    }

    pub async fn new(config: Config) -> anyhow::Result<App> {
        let kube_executor = config.executor == "kube";
        let mut environments = Environments::load(&config.environments_dir, kube_executor)?;
        if kube_executor {
            environments.load_images(&config.environment_images)?;
            environments.bind_verify_image(&config.verify_image)?;
        }
        anyhow::ensure!(
            kube_executor || config.environment_images.is_empty(),
            "QED_ENVIRONMENT_IMAGES requires the Kubernetes executor"
        );
        config.pair_groups.check(&environments)?;
        let inactive = config.inactive_fast_path_settings();
        for s in &inactive {
            tracing::warn!(
                setting = s.setting,
                reason = s.reason,
                "a configured fast path setting applies to no run; update or remove it (docs/operations.md)"
            );
        }
        crate::metrics::fast_path_inactive(&inactive);
        let pool = qed_core::db::connect(&config.database_url, 8, 120_000).await?;
        // The site reads which toolchains QED can check from `environments`.
        for (env, _, reference_sha256) in environments.by_id.values() {
            qed_core::db::registry::upsert_environment(
                &pool,
                &qed_core::db::registry::EnvironmentRow {
                    id: &env.id,
                    toolchain: &env.toolchain,
                    packages: &serde_json::to_value(&env.packages)?,
                    image_digest: env.images.get("verify").map(|s| s.as_str()),
                    kernels: &serde_json::to_value(&env.kernels)?,
                    kernel_profile: &env.kernel_profile,
                    reference_sha256,
                },
            )
            .await?;
        }
        let blobs: Arc<dyn BlobStore> = match &config.blobs {
            Blobs::Local(p) => Arc::new(LocalBlobStore::new(p)),
            Blobs::S3 {
                bucket,
                region,
                endpoint,
                prefix,
                ..
            } => Arc::new(S3BlobStore::new(
                bucket,
                region,
                endpoint.as_deref(),
                prefix,
            )?),
        };
        let mut kube = None;
        let executor: Arc<dyn Executor> = match config.executor.as_str() {
            "local" => {
                let sandbox = match config.sandbox.as_str() {
                    "bwrap" => {
                        anyhow::ensure!(
                            Sandbox::available(),
                            "QED_SANDBOX=bwrap, but bubblewrap does not work here"
                        );
                        Sandbox::Bwrap
                    }
                    "none" => Sandbox::None,
                    other => anyhow::bail!("unknown QED_SANDBOX {other:?}"),
                };
                Arc::new(LocalExecutor::new(sandbox))
            }
            "kube" => {
                let mut k = crate::kube::KubeExecutor::new(&config).await?;
                if config.adopt_secs > 0 {
                    k = k.with_journal(
                        Arc::new(crate::kube::PgJournal(pool.clone())),
                        config.adopt_secs,
                    );
                }
                // Slots stay off unless both settings name some (docs/operations.md, "Slots").
                if config.slots.on() {
                    let client = kube::Client::try_default().await?;
                    let slots = crate::slots::Slots::new(
                        config.slots.clone(),
                        crate::slots::PodSettings::of(&k.settings),
                        Arc::new(crate::slots::KubeSlotCluster::new(
                            client,
                            &k.settings.namespace,
                        )),
                        Arc::new(crate::slots::PgLeases(pool.clone())),
                        crate::slots::kept_runs(&config.slots, config.max_runs)?,
                    );
                    k = k.with_slots(Arc::new(slots));
                }
                let k = Arc::new(k);
                kube = Some(k.clone());
                k
            }
            other => anyhow::bail!("unknown QED_EXECUTOR {other:?}; use local or kube"),
        };
        config
            .pair_groups
            .check_executor(&config.executor, executor.as_ref())?;
        if let Some(k) = &kube {
            config
                .pair_groups
                .check_batch_pods(k.settings.max_output_bytes, config.classes.values().sum())?;
        }
        let signer = log_signer(&config)?;
        let rekor = transparency_log(&config)?;
        let registry_packages = config.registry_policy.clone().and_then(|policy| {
            match crate::registry_packages::RegistryRuntime::load(&config, pool.clone(), &environments, policy) {
                Ok(runtime) => Some(runtime),
                Err(error) => {
                    tracing::warn!(%error, "registry package capture unavailable; ordinary verification remains enabled");
                    None
                }
            }
        });
        let analyzer = if config.analysis_in_child {
            qed_verify::pipeline::Analyzer::this_binary(
                config.analysis_memory_bytes,
                config.analyses_at_once,
            )
        } else {
            qed_verify::pipeline::Analyzer::in_process()
        };
        Ok(App {
            route_lease: Some(std::sync::Mutex::new(None)),
            pool,
            config,
            environments,
            executor,
            kube,
            blobs,
            signer,
            rekor,
            registry_packages,
            sent_alone: Default::default(),
            analyzer: Arc::new(analyzer),
        })
    }
}

/// The log signing key, when one is configured. Production gives it to `qed-worker sign` only.
pub fn log_signer(config: &Config) -> anyhow::Result<Option<LogSigner>> {
    Ok(match &config.log_key {
        None => None,
        Some(LogKey::SeedBase64(seed)) => Some(LogSigner::from_seed_base64(seed)?),
        Some(LogKey::PemFile(path)) => {
            let pem = std::fs::read_to_string(path)
                .map_err(|e| anyhow::anyhow!("QED_LOG_SIGNING_KEY_FILE {}: {e}", path.display()))?;
            Some(LogSigner::from_pkcs8_pem(&pem)?)
        }
    })
}

/// The transparency log signed heads are anchored in, when one is configured.
pub fn transparency_log(config: &Config) -> anyhow::Result<Option<Arc<dyn TransparencyLog>>> {
    Ok(match config.rekor.as_deref() {
        None => None,
        Some("memory") => Some(Arc::new(MemoryLog::default())),
        Some(url) => Some(Arc::new(HttpRekor::new(url)?)),
    })
}

enum ClaimPolicy {
    Fixed { class: String, slots: usize },
    Elastic(jobs::ElasticClasses),
}

// A pin change affects only verification on this worker. Keep polling for other jobs.
pub(crate) fn claim_budget(
    lease: crate::room::Lease,
    reserved: u32,
    paused: bool,
) -> (Option<i64>, i64) {
    if paused {
        (Some(0), 0)
    } else {
        crate::lane::split(lease, reserved)
    }
}

/// Take and run jobs within the configured local slot count and the latest
/// global verify room. Wait for already claimed tasks before returning, or
/// abort them on cancel: the caller then puts their leases back.
async fn job_loop(
    app: Arc<App>,
    policy: ClaimPolicy,
    mut stop: tokio::sync::watch::Receiver<bool>,
    mut cancel: tokio::sync::watch::Receiver<bool>,
    mut room: tokio::sync::watch::Receiver<crate::room::Lease>,
    wake: Option<Arc<tokio::sync::Notify>>,
) {
    let slots = match &policy {
        ClaimPolicy::Fixed { slots, .. } => *slots,
        ClaimPolicy::Elastic(classes) => classes.total_slots(),
    };
    let name = match &policy {
        ClaimPolicy::Fixed { class, .. } => format!("jobs-{class}"),
        ClaimPolicy::Elastic(_) => "jobs-elastic".to_string(),
    };
    let mut running = JoinSet::new();
    let kinds = vec![
        "verify".to_string(),
        "ingest".to_string(),
        "sweep".to_string(),
        "publish".to_string(),
    ];
    while slots > 0 && !*stop.borrow() {
        crate::metrics::loop_progress(&name);
        while let Some(result) = running.try_join_next() {
            report_job_exit(result);
        }
        if running.len() == slots {
            // Every slot is busy, maybe for hours: pass now and then all the same, so that the
            // loop's progress says it is alive.
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                Some(result) = running.join_next() => report_job_exit(result),
                _ = tokio::time::sleep(LOOP_PASS_EVERY) => {}
            }
            continue;
        }
        if *stop.borrow() {
            break;
        }
        // Room held for checks is never batch work's (`lane::split`).
        let lease = *room.borrow();
        let paused = app.verifier_paused();
        let (budget, for_checks) = claim_budget(lease, app.config.interactive.reserved, paused);
        // Let a claim already sent to Postgres return its result. It may have set a lease.
        let claimed = match &policy {
            ClaimPolicy::Fixed { class, .. } => jobs::claim_within_reserving(
                &app.pool,
                &app.config.worker_id,
                &kinds,
                std::slice::from_ref(class),
                app.config.lease_secs,
                budget,
                for_checks,
            )
            .await
            .map(|job| job.map(|job| (job, false))),
            ClaimPolicy::Elastic(classes) => jobs::claim_elastic_reserving(
                &app.pool,
                &app.config.worker_id,
                &kinds,
                classes,
                app.config.lease_secs,
                budget,
                for_checks,
            )
            .await
            .map(|claim| claim.map(|claim| (claim.job, claim.borrowed))),
        };
        // Until a quota read succeeds, only non-verification jobs can be claimed. After
        // that, a full cluster is a normal wait, even if the previous worker holds every slot.
        if lease != crate::room::Lease::Unread {
            crate::health::HEALTH
                .claim_result(!paused && !app.verifier_paused() && claimed.is_ok());
        }
        let delay = match claimed {
            Ok(Some((job, borrowed))) => {
                if borrowed {
                    crate::metrics::elastic_borrowed_claim();
                    tracing::debug!(job = %job.id, "small verification borrowed an idle class slot");
                }
                running.spawn(run_job(app.clone(), job));
                continue;
            }
            Ok(None) => Duration::from_secs(2),
            Err(error) => {
                tracing::warn!(%error, "claiming a job failed");
                Duration::from_secs(5)
            }
        };
        // A new room is a reason to look again at once; a closed channel (no room is measured)
        // is none.
        let room_changed = async {
            if room.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        // A new check wakes the loop; the delay is the fallback.
        let woken = async {
            match &wake {
                Some(wake) => wake.notified().await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            _ = room_changed => {}
            _ = woken => {}
            Some(result) = running.join_next(), if matches!(policy, ClaimPolicy::Elastic(_)) && !running.is_empty() => report_job_exit(result),
            _ = tokio::time::sleep(delay) => {}
        }
    }
    loop {
        tokio::select! {
            biased;
            _ = cancel.changed() => {
                running.abort_all();
                while running.join_next().await.is_some() {}
                return;
            }
            next = running.join_next() => match next {
                Some(result) => report_job_exit(result),
                None => return,
            },
        }
    }
}

fn report_job_exit(result: Result<(), JoinError>) {
    if let Err(error) = result {
        tracing::error!(%error, "job task stopped unexpectedly");
    }
}

async fn run_job(app: Arc<App>, job: jobs::Job) {
    let run = async {
        match job.kind.as_str() {
            "verify" => crate::verify::run(&app, &job).await,
            "sweep" => crate::sweep::run(&app, &job).await,
            "publish" => crate::publish::run(&app, &job).await,
            other => Err(anyhow::anyhow!("unknown job kind {other}")),
        }
    };
    finish_job(&app, &job, run).await;
}

/// Run one job's work and record its failure. A panic is a failure too: the job goes back to
/// the queue with what the panic said and uses its attempt, so that a job that always panics ends
/// after its last attempt. Its run is abandoned, and its lease ends with it.
async fn finish_job(
    app: &App,
    job: &jobs::Job,
    run: impl std::future::Future<Output = anyhow::Result<()>>,
) {
    use futures::FutureExt;
    let result = match std::panic::AssertUnwindSafe(run).catch_unwind().await {
        Ok(result) => result,
        Err(panic) => {
            crate::metrics::task_panicked("job");
            let message = crate::health::panic_message(&*panic);
            tracing::error!(job = %job.id, kind = %job.kind, panic = %message, "a job panicked");
            Err(anyhow::anyhow!(
                "the worker panicked while running the job: {message}"
            ))
        }
    };
    if let Err(error) = result {
        let error = format!("{error:#}");
        tracing::warn!(job = %job.id, kind = %job.kind, %error, "job failed");
        if let Err(error) = jobs::fail(
            &app.pool,
            job.id,
            &app.config.worker_id,
            job.locked_at,
            &error,
        )
        .await
        {
            tracing::error!(%error, "recording a job failure failed");
        }
    }
}

/// The runs that are running, by id ([`qed_core::db::runs::RUNNING_SQL`]), and the publication
/// source checks under way, whose work directories are named the same way.
pub(crate) async fn running_runs(pool: &sqlx::PgPool) -> anyhow::Result<HashSet<String>> {
    let mut running: HashSet<String> = sqlx::query_scalar(qed_core::db::runs::RUNNING_SQL)
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    running.extend(
        sqlx::query_scalar::<_, String>(qed_core::db::batch_publications::CHECKS_UNDER_WAY_SQL)
            .fetch_all(pool)
            .await?,
    );
    running.extend(
        sqlx::query_scalar::<_, String>(
            // The final two minutes are reserved for reaping cancelled Jobs.
            "select id::text from pair_diagnostics where active_until > statement_timestamp()+interval '120 seconds'",
        )
        .fetch_all(pool)
        .await?,
    );
    Ok(running)
}

/// Put back every job this worker holds, without using their attempts (`jobs::release_held`). A
/// member that a pair group sent to run alone goes back with its mark (ADR 0046). When the worker
/// adopts, the runs of the jobs are suspended for the next worker to take up (ADR 0053), and this
/// worker changes nothing of theirs in the cluster from here on.
pub async fn release_held(app: &App, why: &str) -> anyhow::Result<u64> {
    let alone = app.sent_alone.held();
    if let Some(k) = &app.kube {
        k.revoke_fences();
    }
    jobs::release_held(
        &app.pool,
        &app.config.worker_id,
        why,
        &alone,
        app.adopt_secs() > 0,
    )
    .await
}

/// Delete the Jobs, volumes and stale kernel pods left behind by a stopped worker.
pub async fn reap(app: &App, k: &crate::kube::KubeExecutor) -> anyhow::Result<usize> {
    k.reap(|| running_runs(&app.pool)).await
}

/// How long one read of the quotas may take; a read that takes longer counts as failed.
const ROOM_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Start taking jobs: one loop per fixed class with slots, or one elastic loop over the same
/// total slots, and the room's measurement every ten seconds until `stop`. A Kubernetes worker
/// takes other jobs immediately but waits for a successful quota read before leasing verify jobs.
/// Runs of an earlier worker can still hold the quota during a release. The set ends when the
/// loops have finished their jobs, or aborted them after `cancel`.
pub fn take_jobs(
    app: &Arc<App>,
    stop: tokio::sync::watch::Receiver<bool>,
    cancel: tokio::sync::watch::Receiver<bool>,
) -> JoinSet<()> {
    take_jobs_reading(app, stop, cancel, ROOM_READ_EVERY, ROOM_READ_TIMEOUT)
}

/// [`take_jobs`], and the room the loops lease from as it is read: checks of submitted exports
/// claim within the same room (`check_run::check_loop`).
pub fn take_jobs_with_room(
    app: &Arc<App>,
    stop: tokio::sync::watch::Receiver<bool>,
    cancel: tokio::sync::watch::Receiver<bool>,
) -> (
    JoinSet<()>,
    tokio::sync::watch::Receiver<crate::room::Lease>,
) {
    take_jobs_reading_room(app, stop, cancel, ROOM_READ_EVERY, ROOM_READ_TIMEOUT)
}

/// How often the worker reads the quotas.
const ROOM_READ_EVERY: Duration = Duration::from_secs(10);

fn take_jobs_reading(
    app: &Arc<App>,
    stop: tokio::sync::watch::Receiver<bool>,
    cancel: tokio::sync::watch::Receiver<bool>,
    every: Duration,
    read_timeout: Duration,
) -> JoinSet<()> {
    take_jobs_reading_room(app, stop, cancel, every, read_timeout).0
}

fn take_jobs_reading_room(
    app: &Arc<App>,
    stop: tokio::sync::watch::Receiver<bool>,
    cancel: tokio::sync::watch::Receiver<bool>,
    every: Duration,
    read_timeout: Duration,
) -> (
    JoinSet<()>,
    tokio::sync::watch::Receiver<crate::room::Lease>,
) {
    use crate::room::Lease;
    let mut loops = JoinSet::new();
    let first = if app.kube.is_some() {
        Lease::Unread
    } else {
        crate::health::HEALTH.quota_ready();
        Lease::Any
    };
    crate::metrics::lease_budget(first.budget());
    crate::step_memory::describe_metrics(&app.config.interactive.step_memory);
    let (room, rooms) = tokio::sync::watch::channel(first);
    if let Some(slots) = app.kube.as_ref().and_then(|k| k.slots()).cloned() {
        loops.spawn(slots.refill_loop(stop.clone()));
    }
    if let Some(k) = app.kube.clone() {
        loops.spawn(room_loop(
            app.clone(),
            k,
            room,
            every,
            read_timeout,
            stop.clone(),
        ));
    }
    // Each job loop claims verify jobs, so a new check wakes each (ADR 0055, decision 1).
    let mut wakes = vec![];
    let mut wake = || {
        let w = Arc::new(tokio::sync::Notify::new());
        wakes.push(w.clone());
        Some(w)
    };
    if let Some(classes) = &app.config.elastic_classes {
        if classes.total_slots() > 0 {
            loops.spawn(job_loop(
                app.clone(),
                ClaimPolicy::Elastic(classes.clone()),
                stop.clone(),
                cancel.clone(),
                rooms.clone(),
                wake(),
            ));
        }
    } else {
        for (class, slots) in &app.config.classes {
            if *slots > 0 {
                loops.spawn(job_loop(
                    app.clone(),
                    ClaimPolicy::Fixed {
                        class: class.clone(),
                        slots: *slots,
                    },
                    stop.clone(),
                    cancel.clone(),
                    rooms.clone(),
                    wake(),
                ));
            }
        }
    }
    // One listener per worker wakes them.
    if !wakes.is_empty() {
        crate::lane::describe_metrics();
        loops.spawn(crate::lane::listen(app.pool.clone(), wakes, stop.clone()));
    }
    loops.spawn(release_replay_holds(app.clone()));
    tracing::info!(classes = ?app.config.classes, elastic = app.config.elastic_classes.is_some(),
        reserved_for_checks = app.config.interactive.reserved, "taking jobs");
    (loops, rooms)
}

/// Let go every verify job still held for a library replay, once, when the worker starts. QED no
/// longer replays library images (ADR 0058), so no worker holds a job, and one held by a worker of
/// an earlier release is due at once instead of when its hold runs out. A failure leaves each due
/// when its hold runs out, six hours at most after it was held
/// (`db::library_replay::release_holds`).
pub(crate) async fn release_replay_holds(app: Arc<App>) {
    match qed_core::db::library_replay::release_holds(&app.pool).await {
        Ok(0) => {}
        Ok(due) => tracing::info!(due, "verify jobs held for a library replay are due"),
        Err(error) => tracing::warn!(error = %format!("{error:#}"),
            "the verify jobs held for a library replay could not be let go; each is due when its hold runs out"),
    }
}

/// Measure what the quotas leave for runs at once and then `every` until `stop`, send it to the job
/// loops, and record the reading for the jobs a room of zero keeps waiting.
async fn room_loop(
    app: Arc<App>,
    k: Arc<crate::kube::KubeExecutor>,
    room: tokio::sync::watch::Sender<crate::room::Lease>,
    every: Duration,
    read_timeout: Duration,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    let mut reading = crate::room::Reading::default();
    let mut poll = tokio::time::interval(every);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut too_big = std::collections::BTreeSet::new();
    loop {
        tokio::select! {
            _ = poll.tick() => {}
            result = stop.changed() => {
                if result.is_err() {
                    return;
                }
            }
        }
        if *stop.borrow() {
            return;
        }
        crate::metrics::loop_progress("room");
        // A stop does not wait for a read in flight.
        let measured = tokio::select! {
            measured = measure_room(&app, &k, &mut reading, &room, read_timeout) => measured,
            _ = stop.changed() => return,
        };
        // A starting worker must not clear the previous worker's shared room reading.
        if reading.last_good().is_none() {
            continue;
        }
        // Logged when it starts, not on every read.
        let now_too_big: std::collections::BTreeSet<String> = measured
            .iter()
            .flat_map(|m| &m.by_resource)
            .filter(|(_, r)| r.need > r.hard)
            .map(|(resource, _)| resource.clone())
            .collect();
        for resource in now_too_big.difference(&too_big) {
            let r = &measured.as_ref().map(|m| m.by_resource[resource]);
            tracing::error!(%resource, room = ?r,
                "a run needs more than the quota allows; no verify job is leased");
        }
        too_big = now_too_big;
        // A reading stays current a little past the next one, and lapses without it.
        match note_room(&app, measured.as_ref(), every.mul_f64(2.5)).await {
            Ok(held) => crate::metrics::room_held_outside_qed(held),
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "recording the room's reading failed")
            }
        }
    }
}

/// Record what the room loop read for each class this worker takes (`jobs::note_room`): no room
/// for a verify job, and why, or room. A verify job has no room when the quotas leave room for no
/// run. The reading stays current for `fresh_for`, and the batch status shows it on the jobs it
/// keeps back. No job is ended for it. Returns whether something other than QED holds the room:
/// the quotas leave room for no run, and no verify job runs.
async fn note_room(
    app: &App,
    measured: Option<&crate::room::Room>,
    fresh_for: Duration,
) -> anyhow::Result<bool> {
    let classes: Vec<String> = app
        .config
        .classes
        .iter()
        .filter(|(_, slots)| **slots > 0)
        .map(|(class, _)| class.clone())
        .collect();
    let why = match measured {
        Some(r) if r.runs == 0 => Some(crate::room::no_room_why(r)),
        _ => None,
    };
    let qed_runs =
        jobs::note_room(&app.pool, &classes, why.as_deref(), fresh_for.as_secs_f64()).await?;
    Ok(measured.is_some_and(|r| r.runs == 0) && !qed_runs)
}

/// Measure the room once, within `read_timeout`, and send the job loops what `reading` makes of
/// it (`room::Reading`). Keep `Lease::Unread` until a read succeeds. After that, a reading with
/// no applicable quota or a minute without a fresh reading leaves only `QED_MAX_RUNS` as a cap.
async fn measure_room(
    app: &App,
    k: &crate::kube::KubeExecutor,
    reading: &mut crate::room::Reading,
    room: &tokio::sync::watch::Sender<crate::room::Lease>,
    read_timeout: Duration,
) -> Option<crate::room::Room> {
    let now = std::time::Instant::now();
    let read = tokio::time::timeout(read_timeout, k.room(|| running_runs(&app.pool))).await;
    let measured = match read.unwrap_or_else(|_| {
        Err(anyhow::anyhow!(
            "no answer within {} s",
            read_timeout.as_secs_f64()
        ))
    }) {
        Ok(measured) => {
            crate::health::HEALTH.quota_ready();
            crate::metrics::room_read(chrono::Utc::now().timestamp());
            if let Some(slots) = k.slots() {
                slots.note_room(measured.clone());
            }
            reading.read(now, measured)
        }
        Err(error) => {
            let last = reading.failed(now);
            if reading.failures() == 1 {
                tracing::warn!(error = %format!("{error:#}"),
                    "reading the quotas failed; verification waits for the first successful read, then keeps the last reading for a minute");
            }
            // None after a failed first read is not a successful reading of an empty quota list.
            reading.last_good()?;
            last
        }
    };
    crate::metrics::room(measured.as_ref());
    // QED no longer replays a library (ADR 0058), so no run's room is reserved for one.
    let lease = crate::room::lease_of(measured.as_ref(), app.config.max_runs, 0);
    crate::metrics::lease_budget(lease.budget());
    room.send_replace(lease);
    measured
}

/// Read metrics on a fixed cadence independent of signing and anchoring the log.
pub async fn metrics_loop(app: Arc<App>, mut stop: tokio::sync::watch::Receiver<bool>) {
    let classes: Vec<_> = app
        .config
        .classes
        .iter()
        .filter(|(_, slots)| **slots > 0)
        .map(|(class, _)| class.clone())
        .collect();
    let mut poll = tokio::time::interval(Duration::from_secs(30));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    while !*stop.borrow() {
        tokio::select! {
            _ = poll.tick() => {
                if let Err(error) = crate::metrics::refresh(&app.pool, &classes, app.config.elastic_classes.as_ref()).await {
                    tracing::warn!(%error, "refreshing metrics failed");
                }
            }
            result = stop.changed() => {
                if result.is_err() {
                    return;
                }
            }
        }
    }
}

/// How often housekeeping removes what ended runs left in the cluster and in the work root.
const REAP_INTERVAL: Duration = Duration::from_secs(60);

/// How long after it starts the worker raises drafts that site pods of the release before
/// interactive checks queued as batch work (`jobs::RAISE_EARLIER_DRAFTS`): by then the site's
/// rolling update has replaced them.
const EARLIER_DRAFTS_FOR: Duration = Duration::from_secs(3600);

/// The most one housekeeping step takes. One that takes longer is tried again
/// on the next pass, so that a pass ends well within `health::STALE` even while the database or
/// the API server does not answer.
const HOUSEKEEPING_STEP: Duration = Duration::from_secs(60);

/// How often a job loop with every slot busy passes all the same, to show it is alive.
const LOOP_PASS_EVERY: Duration = Duration::from_secs(30);

/// What housekeeping uses beside the App. Tests shorten the waits and replace the signing pass.
pub(crate) struct Keeper {
    /// Where its progress is stamped: [`crate::health::HEALTH`].
    pub health: &'static crate::health::Health,
    /// [`HOUSEKEEPING_STEP`].
    pub step: Duration,
    /// Between passes: 15 seconds.
    pub pause: Duration,
    /// One signing pass: [`crate::signer::sign_and_anchor`].
    pub sign: fn(Arc<App>) -> futures::future::BoxFuture<'static, anyhow::Result<()>>,
}

impl Keeper {
    fn worker() -> Keeper {
        Keeper {
            health: &crate::health::HEALTH,
            step: HOUSEKEEPING_STEP,
            pause: Duration::from_secs(15),
            sign: |app| {
                futures::FutureExt::boxed(async move {
                    crate::signer::sign_and_anchor(&app).await.map(|_| ())
                })
            },
        }
    }

    /// Housekeeping made progress: `/healthz` and the metrics say so.
    fn progress(&self) {
        self.health.housekeeping_done();
        crate::metrics::loop_progress("housekeeping");
    }

    /// `step`, cut short after [`Keeper::step`]; `None` when it was.
    async fn bounded<T>(&self, step: impl std::future::Future<Output = T>) -> Option<T> {
        tokio::time::timeout(self.step, step).await.ok()
    }
}

/// Release expired leases every 15 seconds, sign the log head when due, and remove what ended runs
/// left in the cluster every minute. `serve` (the long-running worker; `drain`, which stops when
/// the queue is empty, does not): also queue the re-verification sweeps that are due, and remove
/// every minute what earlier workers left in the work root ([`clean_work_root`]), and for its first
/// hour raise the drafts that earlier site pods queued as batch work. Each step stamps
/// the worker's liveness (`crate::health`) and is cut short after [`HOUSEKEEPING_STEP`]; signing
/// runs beside them in a task of its own. A pass that does not end within `health::STALE` means
/// the worker is stuck.
pub async fn housekeeping(app: Arc<App>, stop: tokio::sync::watch::Receiver<bool>, serve: bool) {
    keep_house(app, stop, serve, Keeper::worker()).await
}

pub(crate) async fn keep_house(
    app: Arc<App>,
    stop: tokio::sync::watch::Receiver<bool>,
    serve: bool,
    keeper: Keeper,
) {
    let mut last_sign =
        std::time::Instant::now() - Duration::from_secs(app.config.head_interval_secs);
    let mut last_reap = std::time::Instant::now() - REAP_INTERVAL;
    let started = keeper.health.started();
    let mut signing: Option<tokio::task::JoinHandle<()>> = None;
    loop {
        if *stop.borrow() {
            break;
        }
        keeper.progress();
        match keeper
            .bounded(jobs::release_expired(&app.pool, app.adopt_secs() > 0))
            .await
        {
            Some(Ok(n)) if n > 0 => {
                tracing::info!(released = n, "released jobs whose lease ran out")
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => tracing::warn!(error = %e, "releasing expired leases failed"),
            None => tracing::warn!("releasing expired leases took too long; trying again"),
        }
        keeper.progress();
        // Signing runs in a task of its own, one pass at a time: a pass that anchors a head records
        // it before it returns, so it is never cut short, and a slow one never holds housekeeping.
        if signing.as_ref().is_some_and(|pass| pass.is_finished())
            && let Some(pass) = signing.take()
            && let Err(e) = pass.await
            && e.is_panic()
        {
            let why = crate::health::panic_message(&*e.into_panic());
            crate::metrics::task_panicked("signing");
            keeper.health.side_panicked("signing", &why);
            tracing::error!(panic = %why, "signing the log head panicked; it is tried again when due");
        }
        if signing.is_none()
            && last_sign.elapsed() >= Duration::from_secs(app.config.head_interval_secs)
        {
            last_sign = std::time::Instant::now();
            let pass = (keeper.sign)(app.clone());
            signing = Some(tokio::spawn(async move {
                if let Err(e) = pass.await {
                    tracing::warn!(error = %format!("{e:#}"), "signing the log head failed");
                }
            }));
        }
        if serve {
            match keeper.bounded(crate::sweep::schedule(&app)).await {
                Some(Ok(n)) if n > 0 => tracing::info!(queued = n, "re-verification sweeps queued"),
                Some(Ok(_)) => {}
                Some(Err(e)) => tracing::warn!(error = %format!("{e:#}"), "queueing sweeps failed"),
                None => tracing::warn!("queueing sweeps took too long; trying again"),
            }
            keeper.progress();
        }
        if last_reap.elapsed() >= REAP_INTERVAL {
            last_reap = std::time::Instant::now();
            // Suspended runs nobody can take up any more go to the reaper (ADR 0053).
            match keeper
                .bounded(qed_core::db::runs::expire_suspended(
                    &app.pool,
                    app.adopt_secs(),
                ))
                .await
            {
                Some(Ok(n)) if n > 0 => {
                    tracing::info!(abandoned = n, "abandoned suspended runs nobody took up");
                    crate::metrics::runs_taken_up("expired", n);
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    tracing::warn!(error = %e, "abandoning expired suspended runs failed")
                }
                None => tracing::warn!("abandoning expired suspended runs took too long"),
            }
            match keeper
                .bounded(qed_core::db::runs::forget_journals(&app.pool))
                .await
            {
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    tracing::warn!(error = %e, "deleting the journals of ended runs failed")
                }
                None => tracing::warn!("deleting the journals of ended runs took too long"),
            }
            keeper.progress();
            // Slot leases of runs recorded or abandoned long since (ADR 0055).
            match keeper
                .bounded(qed_core::db::slot_leases::prune(
                    &app.pool,
                    chrono::Utc::now() - SLOT_LEASES_KEPT,
                ))
                .await
            {
                Some(Ok(_)) => {}
                Some(Err(e)) => tracing::warn!(error = %e, "deleting old slot leases failed"),
                None => tracing::warn!("deleting old slot leases took too long"),
            }
            keeper.progress();
            if let Some(k) = &app.kube {
                match keeper.bounded(reap(&app, k)).await {
                    Some(Ok(n)) if n > 0 => {
                        tracing::info!(removed = n, "removed resources of runs that ended")
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        tracing::warn!(error = %format!("{e:#}"), "reaping run resources failed")
                    }
                    None => tracing::warn!("reaping run resources took too long; trying again"),
                }
                keeper.progress();
            }
            if serve && started.elapsed().is_ok_and(|e| e < EARLIER_DRAFTS_FOR) {
                match keeper.bounded(jobs::raise_earlier_drafts(&app.pool)).await {
                    Some(Ok(n)) if n > 0 => tracing::info!(
                        raised = n,
                        "drafts an earlier site queued as batch work are interactive now"
                    ),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        tracing::warn!(error = %e, "raising drafts an earlier site queued failed")
                    }
                    None => tracing::warn!("raising drafts an earlier site queued took too long"),
                }
                keeper.progress();
            }
            if serve {
                match keeper.bounded(clean_work_root(&app, started)).await {
                    Some(Ok(Some(left))) => left.log("an earlier worker"),
                    Some(Ok(None)) => {
                        still_cleaning(&app.config.work_root);
                    }
                    Some(Err(e)) => tracing::warn!(error = %format!("{e:#}"),
                        "removing what earlier workers left in the work root failed"),
                    None => tracing::warn!(
                        "removing what earlier workers left in the work root takes long; it goes on"
                    ),
                }
                keeper.progress();
            }
        }
        keeper.health.alive();
        tokio::time::sleep(keeper.pause).await;
    }
}

/// How long a slot lease is kept: far longer than any run, which records or abandons its leases
/// with it.
const SLOT_LEASES_KEPT: chrono::TimeDelta = chrono::TimeDelta::days(7);

/// After the grace period: for aborted job tasks to return, to put their jobs back, to remove what
/// their runs left in the cluster, and then their work directories. With the default grace of
/// 25 s the worker is gone within 50 s, before the kubelet's 60 s (stubbi/cloud
/// deploy/apps/qed/worker.yaml).
const ABORT_WAIT: Duration = Duration::from_secs(5);
const RELEASE_WAIT: Duration = Duration::from_secs(5);
const REAP_WAIT: Duration = Duration::from_secs(10);
const CLEAN_WAIT: Duration = Duration::from_secs(5);

/// Why a job went back when its worker stopped.
const STOPPED: &str = "the worker stopped before the run ended; the run starts again";

/// Wait up to `grace` for the job loops, which were told to stop, to finish their jobs, or until
/// `cut_short` ends, such as at a second signal. Then abort the jobs still running (`cancel`), put
/// back the jobs this worker holds without using their attempts, remove what their runs left in
/// the cluster, and for `serve` the run directories in the work root whose runs are not running.
/// Every wait is bounded. Returns whether jobs were still running at the end of the wait.
pub async fn shut_down(
    app: &App,
    job_loops: &mut JoinSet<()>,
    cancel: &tokio::sync::watch::Sender<bool>,
    grace: Duration,
    cut_short: impl std::future::Future<Output = ()>,
    serve: bool,
) -> bool {
    let drained = async {
        while let Some(result) = job_loops.join_next().await {
            if let Err(error) = result {
                tracing::error!(%error, "job loop stopped unexpectedly");
            }
        }
    };
    // Answers from the cache must not name this worker's verifier once it stops.
    let _ = tokio::time::timeout(RELEASE_WAIT, crate::input_cache::forget(app)).await;
    let late = tokio::select! {
        waited = tokio::time::timeout(grace, drained) => waited.is_err(),
        () = cut_short => true,
    };
    if late {
        tracing::warn!("jobs still running after the grace period go back to the queue");
        let _ = cancel.send(true);
        let _ = tokio::time::timeout(ABORT_WAIT, async {
            while job_loops.join_next().await.is_some() {}
        })
        .await;
    }
    release(app).await;
    if let Some(slots) = app.kube.as_ref().and_then(|k| k.slots())
        && tokio::time::timeout(CLEAN_WAIT, slots.clear())
            .await
            .is_err()
    {
        tracing::warn!("the slot pods were not all deleted at the stop");
    }
    if serve {
        clean(app).await;
    }
    late
}

/// Remove the run directories and staged archives in the work root whose runs are not running
/// now: those of jobs aborted at the deadline, whose tasks may not have removed them.
async fn clean(app: &App) {
    match tokio::time::timeout(
        CLEAN_WAIT,
        clean_work_root(app, std::time::SystemTime::now()),
    )
    .await
    {
        Ok(Ok(Some(left))) => left.log("this worker"),
        Ok(Ok(None)) => tracing::warn!("housekeeping's removal in the work root still runs"),
        Ok(Err(error)) => {
            tracing::warn!(error = %format!("{error:#}"), "removing what runs left in the work root failed")
        }
        Err(_) => tracing::warn!("removing what runs left in the work root took too long"),
    }
}

/// Put back the jobs this worker still holds, without using their attempts, and remove what their
/// runs left in the cluster, so that the next worker finds the quota free. What fails here the
/// lease expiry and the next worker's reaper recover.
async fn release(app: &App) {
    match tokio::time::timeout(RELEASE_WAIT, release_held(app, STOPPED)).await {
        Ok(Ok(0)) => return,
        Ok(Ok(n)) => tracing::info!(released = n, "put back the jobs that were still running"),
        Ok(Err(error)) => {
            tracing::warn!(error = %format!("{error:#}"), "putting back the running jobs failed; their leases will run out");
            return;
        }
        Err(_) => {
            tracing::warn!(
                "putting back the running jobs took too long; their leases will run out"
            );
            return;
        }
    }
    let Some(k) = &app.kube else { return };
    match tokio::time::timeout(REAP_WAIT, reap(app, k)).await {
        Ok(Ok(n)) => tracing::info!(removed = n, "removed the Jobs and volumes of those runs"),
        Ok(Err(error)) => {
            tracing::warn!(error = %format!("{error:#}"), "removing the Jobs and volumes of those runs failed")
        }
        Err(_) => tracing::warn!("removing the Jobs and volumes of those runs took too long"),
    }
}

/// The directory under the work root where the Kubernetes executor stages archives
/// (`kube::KubeExecutor::staging_dir`).
const STAGING_DIR: &str = ".qed-staging";

/// What [`clean_work_root`] removed and kept.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Leftovers {
    /// Run directories removed.
    pub removed: usize,
    /// Staged archives removed.
    pub staged: usize,
    /// Run directories kept because their runs still count as running.
    pub kept: usize,
}

impl Leftovers {
    pub fn log(&self, by: &str) {
        if self.removed > 0 || self.staged > 0 {
            tracing::info!(
                removed = self.removed,
                staged = self.staged,
                kept = self.kept,
                by,
                "removed run directories and staged archives left in the work root"
            );
        }
    }
}

/// Remove from the work root (`QED_WORK_ROOT`) what was last changed before `before`: the
/// directories of runs that are not running ([`running_runs`]), and staged archives. A worker that
/// ended without shutting down (the out-of-memory killer, say) leaves them on the pod's work
/// volume, which the next worker in the pod would otherwise fill. Housekeeping passes the time
/// this worker started, so that nothing of its own is touched while it runs; the shutdown passes
/// the time it stops, after its jobs went back. What cannot be removed is logged and left.
pub async fn clean_work_root(
    app: &App,
    before: std::time::SystemTime,
) -> anyhow::Result<Option<Leftovers>> {
    let running = running_runs(&app.pool).await?;
    let root = app.config.work_root.clone();
    // A removal that a caller stopped waiting for goes on in its thread; until it ends, another
    // would race it over the same entries.
    let Some(cleaning) = Cleaning::start(&root) else {
        return Ok(None);
    };
    Ok(Some(
        tokio::task::spawn_blocking(move || {
            let left = clean_dir(&root, &running, before);
            drop(cleaning);
            left
        })
        .await?,
    ))
}

/// How long a removal in the work root runs before housekeeping logs at warn that it still runs.
/// Until it ends no other removal starts, and the volume fills.
const CLEANING_TOO_LONG: Duration = Duration::from_secs(600);

/// Housekeeping found the last removal in `root` still running: logged at info, and at warn with
/// its age once it has run longer than [`CLEANING_TOO_LONG`]. Returns whether it warned.
fn still_cleaning(root: &Path) -> bool {
    let age = Cleaning::age(root).unwrap_or_default();
    let too_long = age > CLEANING_TOO_LONG;
    if too_long {
        tracing::warn!(
            seconds = age.as_secs(),
            "the removal of what earlier workers left in the work root does not end; nothing \
             else is removed there until it does"
        );
    } else {
        tracing::info!("the last removal of what earlier workers left in the work root still runs");
    }
    too_long
}

/// The work roots a removal runs in now, with when it started.
static CLEANING: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, std::time::Instant>>,
> = std::sync::LazyLock::new(Default::default);

/// A removal under way in a work root; it ends when dropped.
struct Cleaning(std::path::PathBuf);

impl Cleaning {
    /// `None` while another removal runs in `root`.
    fn start(root: &Path) -> Option<Cleaning> {
        let mut roots = CLEANING.lock().unwrap_or_else(|e| e.into_inner());
        if roots.contains_key(root) {
            return None;
        }
        roots.insert(root.to_path_buf(), std::time::Instant::now());
        Some(Cleaning(root.to_path_buf()))
    }

    /// How long the removal in `root` has run; `None` when none runs.
    fn age(root: &Path) -> Option<Duration> {
        let roots = CLEANING.lock().unwrap_or_else(|e| e.into_inner());
        roots.get(root).map(|started| started.elapsed())
    }
}

impl Drop for Cleaning {
    fn drop(&mut self) {
        CLEANING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

fn clean_dir(root: &Path, running: &HashSet<String>, before: std::time::SystemTime) -> Leftovers {
    let mut out = Leftovers::default();
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(root = %root.display(), error = %e, "the work root cannot be listed");
            }
            return out;
        }
    };
    let old = |path: &Path| {
        std::fs::symlink_metadata(path)
            .and_then(|m| m.modified())
            .is_ok_and(|changed| changed < before)
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // A link is never followed: the worker makes directories and files here, never links.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name == STAGING_DIR && kind.is_dir() {
            for staged in std::fs::read_dir(&path).into_iter().flatten().flatten() {
                let staged = staged.path();
                if old(&staged) && remove(&staged) {
                    out.staged += 1;
                }
            }
            continue;
        }
        let Some(run) = name.strip_prefix("qed-run-") else {
            continue;
        };
        if !kind.is_dir() || !old(&path) {
            continue;
        }
        if running.contains(&run.to_ascii_lowercase()) {
            out.kept += 1;
        } else if remove(&path) {
            out.removed += 1;
        }
    }
    out
}

/// Remove `path`, a directory with what it holds or a file; whether it is gone.
fn remove(path: &Path) -> bool {
    let removed = match std::fs::symlink_metadata(path) {
        Ok(md) if md.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) => Err(e),
    };
    match removed {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "a leftover in the work root cannot be removed");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kube::{Cluster, KubeExecutor, Labelled, Quota, Ran, RunPod, Staging};
    use async_trait::async_trait;
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;
    use object_store::signer::Method;
    use qed_verify::local::{Command, Outcome};
    use std::path::Path;

    /// Reading the room must cost only what is running, even after many runs have ended.
    #[tokio::test]
    async fn running_runs_do_not_scan_history() -> anyhow::Result<()> {
        let Some(pool) = crate::testing::pool().await else {
            return Ok(());
        };
        sqlx::query(
            "insert into runs (id, kind, state)
             select gen_random_uuid(), 'pair', 'abandoned' from generate_series(1, 100000)",
        )
        .execute(&pool)
        .await?;
        let active: uuid::Uuid = sqlx::query_scalar(
            "insert into runs (id, kind, state) values (gen_random_uuid(), 'pair', 'running')
             returning id",
        )
        .fetch_one(&pool)
        .await?;
        sqlx::query("analyze runs").execute(&pool).await?;
        let plan: serde_json::Value = sqlx::query_scalar(&format!(
            "explain (analyze, buffers, format json) {}",
            qed_core::db::runs::RUNNING_SQL
        ))
        .fetch_one(&pool)
        .await?;
        let root = &plan[0]["Plan"];
        let buffers = root["Shared Hit Blocks"].as_u64().unwrap()
            + root["Shared Read Blocks"].as_u64().unwrap();
        assert!(buffers < 100, "{buffers} buffers: {plan}");
        assert_eq!(
            running_runs(&pool).await?,
            HashSet::from([active.to_string()])
        );
        Ok(())
    }

    /// Never finishes a step, so that a claimed job stays running.
    struct Stuck;

    #[async_trait]
    impl Executor for Stuck {
        async fn run(
            &self,
            _cmd: Command,
            _log: tokio::sync::mpsc::Sender<Vec<u8>>,
        ) -> anyhow::Result<Outcome> {
            std::future::pending().await
        }
        fn sandbox(&self) -> String {
            "stuck".into()
        }
        fn image(&self) -> String {
            "image".into()
        }
        fn host(&self) -> String {
            "host".into()
        }
    }

    /// A namespace whose only quota is `quota`, with nothing labelled with a run.
    struct Quoted(Quota);

    #[async_trait]
    impl Cluster for Quoted {
        async fn create_volume(&self, _pvc: &PersistentVolumeClaim) -> anyhow::Result<()> {
            Ok(())
        }
        async fn delete_volume(&self, _name: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn run_job(
            &self,
            _job: &Job,
            _wait: Duration,
            _log: &tokio::sync::mpsc::Sender<Vec<u8>>,
            _fast_terminal_poll: bool,
        ) -> anyhow::Result<Ran> {
            anyhow::bail!("the steps run elsewhere in this test")
        }
        async fn delete_job(&self, _name: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn labelled(&self) -> anyhow::Result<Vec<Labelled>> {
            Ok(vec![])
        }
        async fn quotas(&self) -> anyhow::Result<Vec<Quota>> {
            Ok(vec![self.0.clone()])
        }
        async fn run_pods(&self) -> anyhow::Result<Vec<RunPod>> {
            Ok(vec![])
        }
    }

    /// A namespace whose API server never answers a read of the quotas.
    struct Hanging;

    #[async_trait]
    impl Cluster for Hanging {
        async fn create_volume(&self, _pvc: &PersistentVolumeClaim) -> anyhow::Result<()> {
            Ok(())
        }
        async fn delete_volume(&self, _name: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn run_job(
            &self,
            _job: &Job,
            _wait: Duration,
            _log: &tokio::sync::mpsc::Sender<Vec<u8>>,
            _fast_terminal_poll: bool,
        ) -> anyhow::Result<Ran> {
            anyhow::bail!("the steps run elsewhere in this test")
        }
        async fn delete_job(&self, _name: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn labelled(&self) -> anyhow::Result<Vec<Labelled>> {
            Ok(vec![])
        }
        async fn quotas(&self) -> anyhow::Result<Vec<Quota>> {
            std::future::pending().await
        }
        async fn run_pods(&self) -> anyhow::Result<Vec<RunPod>> {
            Ok(vec![])
        }
    }

    struct NoStaging;

    #[async_trait]
    impl Staging for NoStaging {
        async fn put_file(&self, _key: &str, _file: &Path) -> anyhow::Result<()> {
            anyhow::bail!("no staging in this test")
        }
        async fn put_bytes(&self, _key: &str, _bytes: Vec<u8>) -> anyhow::Result<()> {
            anyhow::bail!("no staging in this test")
        }
        async fn get_to_file(&self, _key: &str, _to: &Path, _max: u64) -> anyhow::Result<u64> {
            anyhow::bail!("no staging in this test")
        }
        async fn get_bytes(&self, _key: &str, _max: u64) -> anyhow::Result<Vec<u8>> {
            anyhow::bail!("no staging in this test")
        }
        async fn url(&self, _method: Method, _key: &str, _ttl: Duration) -> anyhow::Result<String> {
            anyhow::bail!("no staging in this test")
        }
        async fn delete_prefix(&self, _prefix: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_verifier_pin_pause_blocks_batch_and_interactive_verification_claims() {
        use crate::room::Lease;
        for lease in [Lease::Any, Lease::Within(8), Lease::Unread] {
            assert_eq!(claim_budget(lease, 2, true), (Some(0), 0));
            assert_eq!(claim_budget(lease, 2, false), crate::lane::split(lease, 2));
        }
    }

    /// 7 Dec 2026, 16:23: a new worker started while volumes of the old one's runs held the claim
    /// quota, leased as many runs as it had slots, and the quota refused them. The job loops lease
    /// within the room from their first claim on: here the quota allows 2 claims, a run that ended
    /// holds 1, so of three queued pairs one runs, though the class has four slots.
    #[tokio::test]
    async fn the_job_loops_lease_within_the_room_from_the_first_claim() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = tempfile::Builder::new()
            .prefix("qed-room-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let quota = Quota {
            hard: [("persistentvolumeclaims".to_string(), 2)].into(),
            used: [("persistentvolumeclaims".to_string(), 1)].into(),
        };
        let settings = crate::kube::spec::test_settings(&root.path().join("work"));
        let kube = KubeExecutor::with(Arc::new(Quoted(quota)), Arc::new(NoStaging), settings);
        let app = Arc::new(crate::testing::app(
            &pool,
            root.path(),
            Arc::new(Stuck),
            Some(Arc::new(kube.unwrap())),
            "M=4",
        ));
        for name in ["a", "b", "c"] {
            crate::testing::pair(&pool, name).await;
        }
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let (cancel, cancelled) = tokio::sync::watch::channel(false);
        let mut loops = take_jobs(&app, stopped, cancelled);
        // The loops claim at once, and look again every two seconds.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let states: Vec<String> =
            sqlx::query_scalar("select state from jobs where kind = 'verify' order by state")
                .fetch_all(&pool)
                .await
                .unwrap();
        // A room of one keeps nothing back: the queued jobs wait behind QED's own run and show
        // nothing.
        let ids: Vec<uuid::Uuid> = sqlx::query_scalar("select id from jobs where state = 'queued'")
            .fetch_all(&pool)
            .await
            .unwrap();
        for id in ids {
            assert_eq!(jobs::room_wait_shown(&pool, id).await.unwrap(), None);
        }
        let _ = stop.send(true);
        let _ = cancel.send(true);
        while loops.join_next().await.is_some() {}
        assert_eq!(states, ["queued", "queued", "running"]);
    }

    /// The actual worker loop borrows idle slots, but the same quota still
    /// bounds verify claims and stopped jobs retain the existing lease path.
    #[tokio::test]
    async fn elastic_job_loop_uses_the_same_room_and_local_slot_cap() {
        let Some(pool) = crate::testing::pool().await else {
            return;
        };
        let root = tempfile::Builder::new()
            .prefix("qed-elastic-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let quota = Quota {
            hard: [("persistentvolumeclaims".into(), 5)].into(),
            used: [("persistentvolumeclaims".into(), 1)].into(),
        };
        let settings = crate::kube::spec::test_settings(&root.path().join("work"));
        let kube = KubeExecutor::with(Arc::new(Quoted(quota)), Arc::new(NoStaging), settings);
        let mut app = crate::testing::app(
            &pool,
            root.path(),
            Arc::new(Stuck),
            Some(Arc::new(kube.unwrap())),
            "S=1,M=6,L=1,XL=0",
        );
        app.config.elastic_classes = Some(jobs::ElasticClasses::new(&app.config.classes).unwrap());
        let app = Arc::new(app);
        for client in 0..4 {
            for request in 0..2 {
                let (_, job) =
                    crate::testing::pair(&pool, &format!("elastic:{client}:{request}")).await;
                sqlx::query("update jobs set cost_class='S' where id=$1")
                    .bind(job)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        }
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let (cancel, cancelled) = tokio::sync::watch::channel(false);
        let mut loops = take_jobs(&app, stopped, cancelled);
        let running = |pool: sqlx::PgPool| async move {
            sqlx::query_scalar::<_, i64>(
                "select count(*) from jobs where kind='verify' and state='running'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while running(pool.clone()).await < 4 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(running(pool.clone()).await, 4);
        assert_eq!(
            app.config
                .elastic_classes
                .as_ref()
                .unwrap()
                .borrowed_slots(&pool)
                .await
                .unwrap(),
            3
        );
        let _ = stop.send(true);
        let _ = cancel.send(true);
        while loops.join_next().await.is_some() {}
        assert_eq!(
            jobs::release_held(&pool, &app.config.worker_id, "fixture stopped", &[], false)
                .await
                .unwrap(),
            4
        );
        assert_eq!(running(pool.clone()).await, 0);
        let attempts: Vec<i32> = sqlx::query_scalar("select attempts from jobs")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert!(attempts.iter().all(|n| *n == 0));
    }

    /// A worker with the elastic claim of production on a quota of `runs` volumes whose steps never
    /// finish, `held` runs held for checks, `batch` queued batch pairs (class M) and `classes`.
    /// Waits until batch work runs `fills` runs.
    async fn lane_fixture(
        pool: &sqlx::PgPool,
        root: &Path,
        runs: i64,
        held: u32,
        batch: usize,
        classes: &str,
        fills: i64,
    ) -> (
        Arc<App>,
        JoinSet<()>,
        tokio::sync::watch::Sender<bool>,
        tokio::sync::watch::Sender<bool>,
    ) {
        let quota = Quota {
            hard: [("persistentvolumeclaims".into(), runs)].into(),
            used: [("persistentvolumeclaims".into(), 0)].into(),
        };
        let settings = crate::kube::spec::test_settings(&root.join("work"));
        let kube = KubeExecutor::with(Arc::new(Quoted(quota)), Arc::new(NoStaging), settings);
        let mut app = crate::testing::app(
            pool,
            root,
            Arc::new(Stuck),
            Some(Arc::new(kube.unwrap())),
            classes,
        );
        app.config.elastic_classes = Some(jobs::ElasticClasses::new(&app.config.classes).unwrap());
        app.config.interactive.reserved = held;
        let app = Arc::new(app);
        for n in 0..batch {
            crate::testing::pair(pool, &format!("batch:{n}")).await;
        }
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let (cancel, cancelled) = tokio::sync::watch::channel(false);
        let loops = take_jobs(&app, stopped, cancelled);
        tokio::time::timeout(Duration::from_secs(10), async {
            while running_in(pool, "priority >= 0").await < fills {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("batch work fills its part of the room");
        // The listener has started; 200 ms let it LISTEN before the first check.
        tokio::time::sleep(Duration::from_millis(200)).await;
        (app, loops, stop, cancel)
    }

    async fn running_in(pool: &sqlx::PgPool, band: &str) -> i64 {
        sqlx::query_scalar(&format!(
            "select count(*) from jobs where kind='verify' and state='running' and {band}"
        ))
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// How long a check queued now waits for a claim, up to `within`.
    async fn claimed_after(pool: &sqlx::PgPool, name: &str, within: Duration) -> Option<Duration> {
        let queued = std::time::Instant::now();
        let (_, job) = crate::testing::check(pool, name).await;
        while queued.elapsed() < within {
            let state: String = sqlx::query_scalar("select state from jobs where id=$1")
                .bind(job)
                .fetch_one(pool)
                .await
                .unwrap();
            if state == "running" {
                return Some(queued.elapsed());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        None
    }

    async fn stop_fixture(
        pool: &sqlx::PgPool,
        app: &App,
        mut loops: JoinSet<()>,
        stop: tokio::sync::watch::Sender<bool>,
        cancel: tokio::sync::watch::Sender<bool>,
    ) {
        let _ = stop.send(true);
        let _ = cancel.send(true);
        while loops.join_next().await.is_some() {}
        jobs::release_held(pool, &app.config.worker_id, "fixture stopped", &[], false)
            .await
            .unwrap();
    }

    /// Checks queued one by one, away from the 2 s poll's phase, and how long each waited for its
    /// claim; the median.
    async fn checks_claimed(pool: &sqlx::PgPool, n: usize) -> (Vec<Duration>, Duration) {
        let mut waits = vec![];
        for i in 0..n {
            let waited = claimed_after(pool, &format!("check:{i}"), Duration::from_secs(5))
                .await
                .expect("a free run takes a check");
            waits.push(waited);
            tokio::time::sleep(Duration::from_millis(330)).await;
        }
        let mut sorted = waits.clone();
        sorted.sort();
        let median = sorted[sorted.len() / 2];
        (waits, median)
    }

    /// ADR 0055, decision 1, with no room held (the default): checks borrow the slots batch work
    /// leaves, as #319 decided, and the listener wakes the loop for each, well before the 2 s poll
    /// that claimed them before. Once the room is full, a check waits for a run to end.
    #[tokio::test]
    async fn a_free_run_takes_a_check_within_milliseconds() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = tempfile::Builder::new()
            .prefix("qed-lane-")
            .tempdir_in("/var/tmp")
            .unwrap();
        // Batch work's class reservation of 4 leaves 6 of the 10 runs free.
        let (app, loops, stop, cancel) =
            lane_fixture(&pool, root.path(), 10, 0, 8, "M=4,S=6", 4).await;
        let (waits, median) = checks_claimed(&pool, 6).await;
        eprintln!("no room held, free runs: checks claimed after {waits:?} (median {median:?})");
        assert!(median < Duration::from_millis(300), "{waits:?}");
        assert_eq!(running_in(&pool, "priority >= 0").await, 4);
        assert_eq!(running_in(&pool, "priority < 0").await, 6);
        assert_eq!(
            claimed_after(&pool, "check:full", Duration::from_millis(600)).await,
            None,
            "no run ended"
        );
        stop_fixture(&pool, &app, loops, stop, cancel).await;
    }

    /// The backend of this test's interactive listener other than `not`, within 10 s.
    async fn listener_backend(pool: &sqlx::PgPool, not: Option<i32>) -> i32 {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let pid: Option<i32> = sqlx::query_scalar(
                    "select pid from pg_stat_activity
                     where application_name = current_setting('application_name')
                       and query ilike 'listen%' and pid <> pg_backend_pid()
                       and pid is distinct from $1
                     order by backend_start desc limit 1",
                )
                .bind(not)
                .fetch_optional(pool)
                .await
                .unwrap();
                if let Some(pid) = pid {
                    return pid;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the worker listens")
    }

    /// The listener's connection ended by the server, as a failover or a restart of Postgres ends
    /// it: the listener connects again, and a check is claimed within milliseconds once more.
    #[tokio::test]
    async fn after_its_connection_is_ended_the_listener_wakes_the_loops_again() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = tempfile::Builder::new()
            .prefix("qed-lane-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let (app, loops, stop, cancel) =
            lane_fixture(&pool, root.path(), 10, 0, 8, "M=4,S=6", 4).await;
        let first = listener_backend(&pool, None).await;
        let ended: bool = sqlx::query_scalar("select pg_terminate_backend($1)")
            .bind(first)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(ended);
        let ended_at = std::time::Instant::now();
        let second = listener_backend(&pool, Some(first)).await;
        eprintln!(
            "listener backend {first} ended; {second} listens {:?} later",
            ended_at.elapsed()
        );
        let (waits, median) = checks_claimed(&pool, 3).await;
        eprintln!("after the listener connected again: checks claimed after {waits:?}");
        assert!(median < Duration::from_millis(300), "{waits:?}");
        stop_fixture(&pool, &app, loops, stop, cancel).await;
    }

    /// With room held for checks, batch work fills only the rest, and a check takes a held run at
    /// once. Without, batch work fills the room and a check waits for a batch run to end: no slot
    /// is kept empty for checks (#319).
    #[tokio::test]
    async fn held_room_takes_a_check_while_batch_work_fills_the_rest() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = tempfile::Builder::new()
            .prefix("qed-lane-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let (app, loops, stop, cancel) =
            lane_fixture(&pool, root.path(), 5, 0, 8, "M=8,S=2", 5).await;
        let waited = claimed_after(&pool, "check:unheld", Duration::from_secs(3)).await;
        eprintln!("no room held, batch work fills the room: check claimed after {waited:?}");
        assert_eq!(waited, None, "no batch run ended");
        assert_eq!(running_in(&pool, "priority >= 0").await, 5);
        stop_fixture(&pool, &app, loops, stop, cancel).await;
        let root = tempfile::Builder::new()
            .prefix("qed-lane-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let pool = crate::testing::pool().await.unwrap();
        let (app, loops, stop, cancel) =
            lane_fixture(&pool, root.path(), 5, 2, 8, "M=8,S=2", 3).await;
        let (waits, median) = checks_claimed(&pool, 2).await;
        eprintln!("2 of 5 runs held: checks claimed after {waits:?} (median {median:?})");
        assert!(median < Duration::from_millis(300), "{waits:?}");
        assert_eq!(running_in(&pool, "priority >= 0").await, 3);
        assert_eq!(running_in(&pool, "priority < 0").await, 2);
        assert_eq!(
            claimed_after(&pool, "check:full", Duration::from_millis(600)).await,
            None
        );
        stop_fixture(&pool, &app, loops, stop, cancel).await;
    }

    /// The API stops answering before we can ask Postgres about active runs. Exercise the
    /// actual lease sent to the job loops without a database or a cluster.
    #[tokio::test]
    async fn a_quota_timeout_cannot_open_verification_before_the_first_reading() {
        use crate::room::{Lease, Reading};
        let root = tempfile::Builder::new()
            .prefix("qed-room-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let settings = crate::kube::spec::test_settings(&root.path().join("work"));
        let kube = KubeExecutor::with(Arc::new(Hanging), Arc::new(NoStaging), settings).unwrap();
        let pool = sqlx::PgPool::connect_lazy("postgresql://localhost/unused").unwrap();
        let mut app = crate::testing::app(&pool, root.path(), Arc::new(Stuck), None, "M=4");
        for cap in [None, Some(4)] {
            app.config.max_runs = cap;
            let (room, lease) = tokio::sync::watch::channel(Lease::Unread);
            let mut reading = Reading::default();
            let timeout = Duration::from_millis(1);
            for _ in 0..2 {
                measure_room(&app, &kube, &mut reading, &room, timeout).await;
                assert_eq!(*lease.borrow(), Lease::Unread);
            }
            assert_eq!(reading.failures(), 2);
        }
    }

    /// The job loops can still take other work while waiting for the first successful read.
    #[tokio::test]
    async fn a_quota_read_that_hangs_holds_back_only_verify_jobs_even_after_timeout() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = tempfile::Builder::new()
            .prefix("qed-room-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let settings = crate::kube::spec::test_settings(&root.path().join("work"));
        let kube = KubeExecutor::with(Arc::new(Hanging), Arc::new(NoStaging), settings);
        let app = Arc::new(crate::testing::app(
            &pool,
            root.path(),
            Arc::new(Stuck),
            Some(Arc::new(kube.unwrap())),
            "M=4",
        ));
        let (_, verify) = crate::testing::pair(&pool, "a").await;
        let other = jobs::enqueue(&pool, jobs::NewJob::new("ingest", serde_json::json!({})))
            .await
            .unwrap();
        let attempts = |id: uuid::Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i32>("select attempts from jobs where id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let (cancel, cancelled) = tokio::sync::watch::channel(false);
        let mut loops = take_jobs_reading(
            &app,
            stopped,
            cancelled,
            ROOM_READ_EVERY,
            Duration::from_millis(500),
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        let before = (attempts(other).await, attempts(verify).await);
        // The loops look again every two seconds; the read has timed out by then.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        let after = attempts(verify).await;
        let _ = stop.send(true);
        let _ = cancel.send(true);
        while loops.join_next().await.is_some() {}
        assert_eq!(
            before,
            (1, 0),
            "the other job is taken while the read hangs"
        );
        assert_eq!(after, 0, "a timeout leaves the verify job queued");
    }

    /// An App whose only quota is `quota`, with the job loops' steps stuck once they start.
    fn quoted_app(pool: &sqlx::PgPool, root: &Path, quota: Quota) -> Arc<App> {
        let settings = crate::kube::spec::test_settings(&root.join("work"));
        let kube = KubeExecutor::with(Arc::new(Quoted(quota)), Arc::new(NoStaging), settings);
        Arc::new(crate::testing::app(
            pool,
            root,
            Arc::new(Stuck),
            Some(Arc::new(kube.unwrap())),
            "M=4",
        ))
    }

    /// One claim allowed, one held by something that is not a running run: room for no run.
    fn full() -> Quota {
        Quota {
            hard: [("persistentvolumeclaims".to_string(), 1)].into(),
            used: [("persistentvolumeclaims".to_string(), 1)].into(),
        }
    }

    /// The job loops and the room loop of an App, reading the room every 100 ms.
    struct Running {
        stop: tokio::sync::watch::Sender<bool>,
        cancel: tokio::sync::watch::Sender<bool>,
        loops: JoinSet<()>,
    }

    impl Running {
        fn start(app: &Arc<App>) -> Running {
            let (stop, stopped) = tokio::sync::watch::channel(false);
            let (cancel, cancelled) = tokio::sync::watch::channel(false);
            let every = Duration::from_millis(100);
            let loops = take_jobs_reading(app, stopped, cancelled, every, Duration::from_secs(5));
            Running {
                stop,
                cancel,
                loops,
            }
        }

        async fn stop(mut self) {
            let _ = self.stop.send(true);
            let _ = self.cancel.send(true);
            while self.loops.join_next().await.is_some() {}
        }
    }

    /// The job's state, attempts and counted wait, and its candidate's state and reason.
    async fn job_and_candidate(
        pool: &sqlx::PgPool,
        job: uuid::Uuid,
    ) -> (String, i32, i64, String, String) {
        sqlx::query_as(
            "select j.state, j.attempts, j.room_waited_secs, c.state, coalesce(c.reason, '')
             from jobs j join candidates c on c.id::text = j.payload->>'candidate'
             where j.id = $1",
        )
        .bind(job)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// What job `job` shows of a wait for room while the loops run: the first look, at least
    /// `settle` after the call, that shows a reason, so that the loops have had that long to lease
    /// or count what they should not. A reading stays current for 2.5 reads of 100 ms; on a busy
    /// machine a pass of the room loop can take longer, so one look after a fixed delay can fall in
    /// a gap between readings. Gives up after `ROOM_WAIT_WITHIN` with the last state it saw.
    async fn shown_after(pool: &sqlx::PgPool, job: uuid::Uuid, settle: Duration) -> jobs::Shown {
        const ROOM_WAIT_WITHIN: Duration = Duration::from_secs(20);
        let start = tokio::time::Instant::now();
        loop {
            let shown = jobs::room_wait_shown(pool, job).await.unwrap();
            if let Some(s) = shown.as_ref().filter(|s| s.why.is_some())
                && start.elapsed() >= settle
            {
                return s.clone();
            }
            if start.elapsed() >= ROOM_WAIT_WITHIN {
                let readings: Vec<String> = sqlx::query_scalar(
                    "select format('%s: full since %s, why %s, qed runs %s, read at %s, \
                            fresh until %s', cost_class, full_since, why, qed_runs, read_at,
                            fresh_until)
                     from room_readings order by cost_class",
                )
                .fetch_all(pool)
                .await
                .unwrap();
                let now: String = sqlx::query_scalar("select now()::text")
                    .fetch_one(pool)
                    .await
                    .unwrap();
                let state = job_and_candidate(pool, job).await;
                panic!(
                    "job {job} showed no wait for room within {ROOM_WAIT_WITHIN:?}: last shown \
                     {shown:?}; job and candidate {state:?}; room readings at {now}: {readings:?}"
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    const NO_ROOM: &str = "the quotas leave room for no run (persistentvolumeclaims: 1 of 1 left \
        behind, 1 needed per run)";

    fn temp() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("qed-room-")
            .tempdir_in("/var/tmp")
            .unwrap()
    }

    /// The owner's review of 7 Dec 2026, and round 5: a room of zero held by something that is not
    /// a QED run keeps every verify job back. They show why, and no job ends for it however long it
    /// lasts, so that a stuck quota cannot fault a backlog; an alert bounds it instead.
    #[tokio::test]
    async fn a_room_held_by_something_else_shows_the_wait_and_ends_nothing() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = temp();
        let app = quoted_app(&pool, root.path(), full());
        let (_, a) = crate::testing::pair(&pool, "a").await;
        let (_, b) = crate::testing::pair(&pool, "b").await;
        // Refused for almost six hours already.
        sqlx::query("update jobs set room_waited_secs = 6 * 3600 - 1")
            .execute(&pool)
            .await
            .unwrap();
        let running = Running::start(&app);
        let shown = shown_after(&pool, a, Duration::from_millis(1000)).await;
        running.stop().await;
        for job in [a, b] {
            let (state, attempts, waited, candidate, _) = job_and_candidate(&pool, job).await;
            assert_eq!(
                (state.as_str(), attempts, waited),
                ("queued", 0, 6 * 3600 - 1)
            );
            assert_eq!(candidate, "queued");
        }
        let why = shown.why;
        assert_eq!(
            why,
            Some(format!("waiting for room in QED's cluster: {NO_ROOM}"))
        );
    }

    /// The alert's signal: no room and no QED verify job running. A running sweep or ingest job
    /// holds no run's room, so it does not count as QED's; a running verify job does; and with
    /// room, nothing is held.
    #[tokio::test]
    async fn the_room_counts_as_held_outside_qed_only_while_no_verify_job_runs() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = temp();
        let app = quoted_app(&pool, root.path(), full());
        let no_room = crate::room::Room {
            runs: 0,
            by_resource: [(
                "persistentvolumeclaims".to_string(),
                crate::room::ResourceRoom {
                    hard: 1,
                    left_behind: 1,
                    need: 1,
                    runs: 0,
                },
            )]
            .into(),
        };
        let fresh = Duration::from_secs(25);
        let (_, verify) = crate::testing::pair(&pool, "verify").await;
        let sweep = jobs::enqueue(&pool, jobs::NewJob::new("sweep", serde_json::json!({})))
            .await
            .unwrap();
        let run = |id: uuid::Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query(
                    "update jobs set state = 'running', locked_by = 'w', attempts = 1,
                            locked_at = now(), lease_expires_at = now() + interval '1 hour'
                     where id = $1",
                )
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
            }
        };
        run(sweep).await;
        assert!(
            note_room(&app, Some(&no_room), fresh).await.unwrap(),
            "a sweep is no run"
        );
        run(verify).await;
        assert!(
            !note_room(&app, Some(&no_room), fresh).await.unwrap(),
            "a verify job is"
        );
        sqlx::query("update jobs set state = 'queued', locked_by = null where id = $1")
            .bind(verify)
            .execute(&pool)
            .await
            .unwrap();
        assert!(note_room(&app, Some(&no_room), fresh).await.unwrap());
        assert!(
            !note_room(&app, None, fresh).await.unwrap(),
            "no reading holds nothing"
        );
    }

    /// When QED's own runs hold the room, the queued jobs are its backlog: they show the wait, and
    /// no time is counted for it.
    #[tokio::test]
    async fn a_room_held_by_qed_runs_shows_the_wait_and_ends_nothing() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = temp();
        let app = quoted_app(&pool, root.path(), full());
        let (_, running) = crate::testing::pair(&pool, "running").await;
        sqlx::query(
            "update jobs set state = 'running', locked_by = 'an earlier worker', attempts = 1,
                    locked_at = now(), lease_expires_at = now() + interval '1 hour'
             where id = $1",
        )
        .bind(running)
        .execute(&pool)
        .await
        .unwrap();
        let (_, queued) = crate::testing::pair(&pool, "queued").await;
        sqlx::query("update jobs set room_waited_secs = 6 * 3600 - 1 where id = $1")
            .bind(queued)
            .execute(&pool)
            .await
            .unwrap();
        let loops = Running::start(&app);
        let shown = shown_after(&pool, queued, Duration::from_millis(1000)).await;
        loops.stop().await;
        let (state, attempts, waited, candidate, _) = job_and_candidate(&pool, queued).await;
        assert_eq!(
            (state.as_str(), attempts, candidate.as_str()),
            ("queued", 0, "queued")
        );
        assert_eq!(waited, 6 * 3600 - 1, "time behind QED's own run is no wait");
        let why = shown.why;
        assert_eq!(
            why,
            Some(format!("waiting for room in QED's cluster: {NO_ROOM}"))
        );
    }

    /// A job the room holds back says why it is queued while the reading lasts, and uses no
    /// attempt. When no worker reads the room any more, the reading lapses and shows nothing.
    #[tokio::test]
    async fn a_job_held_back_by_a_room_of_zero_says_why() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = temp();
        let app = quoted_app(&pool, root.path(), full());
        let (_, job) = crate::testing::pair(&pool, "a").await;
        let loops = Running::start(&app);
        let shown = shown_after(&pool, job, Duration::from_millis(500)).await;
        loops.stop().await;
        let why = shown.why;
        assert_eq!(
            why,
            Some(format!("waiting for room in QED's cluster: {NO_ROOM}"))
        );
        let (state, attempts, _, candidate, _) = job_and_candidate(&pool, job).await;
        assert_eq!(
            (state.as_str(), attempts, candidate.as_str()),
            ("queued", 0, "queued")
        );
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(jobs::room_wait_shown(&pool, job).await.unwrap(), None);
    }

    /// What a worker that was killed left in the work root goes, except the directories of runs
    /// still running and what changed after the cut-off; links are not followed.
    #[test]
    fn cleaning_the_work_root_keeps_running_runs_and_newer_entries() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let dir = |name: &str| {
            let d = root.path().join(name);
            std::fs::create_dir_all(d.join("build/lib")).unwrap();
            std::fs::write(d.join("build/lib/A.olean"), b"olean").unwrap();
            d
        };
        let running = dir("qed-run-0a2f6c1e-0000-4000-8000-000000000001");
        let ended = dir("qed-run-0a2f6c1e-0000-4000-8000-000000000002");
        let other = dir("lean-cache");
        let staging = root.path().join(STAGING_DIR);
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join(".tmpA1b2C3"), b"part").unwrap();
        std::fs::write(root.path().join("qed-run-file"), b"").unwrap();
        std::fs::write(root.path().join(crate::health::MARKER), b"{}").unwrap();
        std::fs::write(outside.path().join("keep"), b"").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("qed-run-link")).unwrap();
        let running_ids = HashSet::from(["0a2f6c1e-0000-4000-8000-000000000001".to_string()]);
        let past = std::time::SystemTime::UNIX_EPOCH;
        assert_eq!(
            clean_dir(root.path(), &running_ids, past),
            Leftovers::default(),
            "nothing changed before the cut-off"
        );
        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        assert_eq!(
            clean_dir(root.path(), &running_ids, later),
            Leftovers {
                removed: 1,
                staged: 1,
                kept: 1
            }
        );
        assert!(running.join("build/lib/A.olean").exists());
        assert!(!ended.exists());
        assert!(other.exists());
        assert!(staging.exists() && std::fs::read_dir(&staging).unwrap().next().is_none());
        assert!(root.path().join("qed-run-file").exists());
        assert!(root.path().join(crate::health::MARKER).exists());
        assert!(outside.path().join("keep").exists());
        assert_eq!(
            clean_dir(&root.path().join("missing"), &running_ids, later),
            Leftovers::default()
        );
    }

    /// The runs the database counts as running keep their directories; the others go.
    #[tokio::test]
    async fn cleaning_the_work_root_asks_the_database_what_runs() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = temp();
        let app = crate::testing::app(&pool, root.path(), Arc::new(Stuck), None, "M=1");
        let running: uuid::Uuid = sqlx::query_scalar(
            "insert into runs (id, kind, state) values (gen_random_uuid(), 'pair', 'running')
             returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let ended: uuid::Uuid = sqlx::query_scalar(
            "insert into runs (id, kind, state) values (gen_random_uuid(), 'pair', 'abandoned')
             returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let work = &app.config.work_root;
        for run in [running, ended] {
            std::fs::create_dir_all(work.join(format!("qed-run-{run}/src"))).unwrap();
        }
        let left = clean_work_root(&app, std::time::SystemTime::now() + Duration::from_secs(60))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((left.removed, left.kept), (1, 1));
        assert!(work.join(format!("qed-run-{running}/src")).exists());
        assert!(!work.join(format!("qed-run-{ended}")).exists());
    }

    /// While a removal runs in the work root, as one housekeeping stopped waiting for does in its
    /// thread, another removes nothing and returns `None`; the shutdown's clean then skips the
    /// work root. Once the first ends, the next removes what is left.
    #[tokio::test]
    async fn cleaning_the_work_root_skips_while_a_removal_runs() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = temp();
        let app = crate::testing::app(&pool, root.path(), Arc::new(Stuck), None, "M=1");
        let ended: uuid::Uuid = sqlx::query_scalar(
            "insert into runs (id, kind, state) values (gen_random_uuid(), 'pair', 'abandoned')
             returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let work = &app.config.work_root;
        std::fs::create_dir_all(work.join(format!("qed-run-{ended}/src"))).unwrap();
        let later = std::time::SystemTime::now() + Duration::from_secs(60);

        let running = Cleaning::start(work).expect("no removal runs in a new work root");
        assert!(Cleaning::start(work).is_none());
        assert!(Cleaning::age(work).is_some());
        assert_eq!(clean_work_root(&app, later).await.unwrap(), None);
        assert!(work.join(format!("qed-run-{ended}/src")).exists());
        // Housekeeping logs the removal at info, and at warn once it has run too long.
        assert!(!still_cleaning(work));
        if let Some(long_ago) =
            std::time::Instant::now().checked_sub(CLEANING_TOO_LONG + Duration::from_secs(1))
        {
            CLEANING
                .lock()
                .unwrap()
                .insert(work.to_path_buf(), long_ago);
            assert!(still_cleaning(work));
        }

        drop(running);
        assert_eq!(Cleaning::age(work), None);
        let left = clean_work_root(&app, later).await.unwrap().unwrap();
        assert_eq!(left.removed, 1);
        assert!(!work.join(format!("qed-run-{ended}")).exists());
        assert_eq!(Cleaning::age(work), None, "the removal ended");
    }

    /// A job whose task panics goes back to the queue with what the panic said and uses its
    /// attempt, so that its lease ends now and its heartbeat stops; a job that always panics ends
    /// after its last attempt.
    #[tokio::test]
    async fn a_job_that_panics_is_recorded_as_failed() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = temp();
        let app = crate::testing::app(&pool, root.path(), Arc::new(Stuck), None, "M=1");
        let (_, id) = crate::testing::pair(&pool, "panics").await;
        let job = jobs::claim_within(
            &pool,
            &app.config.worker_id,
            &["verify".to_string()],
            &["M".to_string()],
            app.config.lease_secs,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(job.id, id);
        let panics = crate::metrics::task_panics("job");
        finish_job(&app, &job, async { panic!("index out of bounds") }).await;
        let (state, attempts, error, locked_by): (String, i32, String, Option<String>) =
            sqlx::query_as("select state, attempts, last_error, locked_by from jobs where id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((state.as_str(), attempts, locked_by), ("queued", 1, None));
        assert_eq!(
            error,
            "the worker panicked while running the job: index out of bounds"
        );
        assert!(crate::metrics::task_panics("job") > panics);
        assert!(
            !jobs::heartbeat(&pool, id, &app.config.worker_id, None, 120)
                .await
                .unwrap(),
            "the lease is not renewed"
        );
    }

    /// The job loops lease every run the quotas leave room for: no library replay keeps one
    /// (ADR 0058), and a verify job kept back says only that the quotas leave no room.
    #[tokio::test]
    async fn verify_jobs_have_all_the_room_the_quotas_leave() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = temp();
        let one = Quota {
            hard: [("persistentvolumeclaims".to_string(), 1)].into(),
            used: [("persistentvolumeclaims".to_string(), 0)].into(),
        };
        let settings = crate::kube::spec::test_settings(&root.path().join("work"));
        let kube = Arc::new(
            KubeExecutor::with(Arc::new(Quoted(one)), Arc::new(NoStaging), settings).unwrap(),
        );
        let app = crate::testing::app(
            &pool,
            root.path(),
            Arc::new(Stuck),
            Some(kube.clone()),
            "M=4",
        );
        let (_, job) = crate::testing::pair(&pool, "has the room").await;
        let (room, lease) = tokio::sync::watch::channel(crate::room::Lease::Unread);
        let mut reading = crate::room::Reading::default();
        // An earlier failure must not keep the worker from using this first successful read.
        reading.failed(std::time::Instant::now());
        let measured = measure_room(&app, &kube, &mut reading, &room, Duration::from_secs(5)).await;
        assert_eq!(measured.as_ref().map(|m| m.runs), Some(1));
        assert_eq!(*lease.borrow(), crate::room::Lease::Within(1));
        let fresh = Duration::from_secs(25);
        assert!(
            !note_room(&app, measured.as_ref(), fresh).await.unwrap(),
            "the quotas leave room"
        );
        assert_eq!(jobs::room_wait_shown(&pool, job).await.unwrap(), None);
    }

    /// A worker that starts lets go every verify job a worker of an earlier release held for a
    /// library replay (ADR 0048, decision 7): QED no longer replays library images (ADR 0058), so
    /// nothing else would before the hold runs out, six hours after it began.
    #[tokio::test]
    async fn a_worker_that_starts_lets_held_jobs_go() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = temp();
        let app = Arc::new(crate::testing::app(
            &pool,
            root.path(),
            Arc::new(Stuck),
            None,
            "M=1",
        ));
        let (_, job) = crate::testing::pair(&pool, "held").await;
        sqlx::query(
            "with held as (
                update jobs set run_after = now() + interval '6 hours' where id = $1
                returning id, run_after)
             insert into library_replay_holds (job_id, environment_id, until)
             select id, 'v4.33.1-fc-9097e2f9', run_after from held",
        )
        .bind(job)
        .execute(&pool)
        .await
        .unwrap();
        let due = || {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, bool>("select run_after <= now() from jobs where id = $1")
                    .bind(job)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        assert!(!due().await, "held");
        release_replay_holds(app.clone()).await;
        assert!(due().await, "due once the worker starts");
        let holds: i64 = sqlx::query_scalar("select count(*) from library_replay_holds")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(holds, 0);
    }

    /// Housekeeping stamps the worker's liveness while every job slot is busy with a step that
    /// never ends: a long verification never makes `/healthz` fail.
    #[tokio::test]
    async fn housekeeping_stamps_liveness_while_a_step_runs_for_ever() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        std::sync::LazyLock::force(&crate::health::HEALTH);
        let root = temp();
        let app = Arc::new(crate::testing::app(
            &pool,
            root.path(),
            Arc::new(Stuck),
            None,
            "M=1",
        ));
        crate::testing::pair(&pool, "for ever").await;
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let (cancel, cancelled) = tokio::sync::watch::channel(false);
        let mut loops = take_jobs(&app, stopped.clone(), cancelled);
        let busy = async {
            loop {
                let running: i64 =
                    sqlx::query_scalar("select count(*) from jobs where state = 'running'")
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                if running == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), busy)
            .await
            .unwrap();
        let before = std::time::Instant::now();
        let house = tokio::spawn(housekeeping(app.clone(), stopped, false));
        let stamped = async {
            while crate::health::HEALTH.housekeeping_at() < before {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let stamped = tokio::time::timeout(Duration::from_secs(10), stamped).await;
        let _ = stop.send(true);
        let _ = cancel.send(true);
        house.abort();
        while loops.join_next().await.is_some() {}
        jobs::release_held(&pool, &app.config.worker_id, "test stopped", &[], false)
            .await
            .unwrap();
        assert!(stamped.is_ok(), "housekeeping stamped no progress");
        assert!(crate::health::HEALTH.check().healthy);
    }

    /// While a removal runs in a work root, one that housekeeping stopped waiting for, say, no
    /// other starts there; one starts in another root, and again once the first has ended.
    #[test]
    fn a_removal_in_the_work_root_runs_alone() {
        let (root, other) = (temp(), temp());
        let first = Cleaning::start(root.path()).unwrap();
        assert!(Cleaning::start(root.path()).is_none());
        assert!(Cleaning::start(other.path()).is_some());
        drop(first);
        assert!(Cleaning::start(root.path()).is_some());
    }

    /// A namespace whose API server never answers a list of what runs left, so that a reap hangs.
    struct NeverLists;

    #[async_trait]
    impl Cluster for NeverLists {
        async fn create_volume(&self, _pvc: &PersistentVolumeClaim) -> anyhow::Result<()> {
            Ok(())
        }
        async fn delete_volume(&self, _name: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn run_job(
            &self,
            _job: &Job,
            _wait: Duration,
            _log: &tokio::sync::mpsc::Sender<Vec<u8>>,
            _fast_terminal_poll: bool,
        ) -> anyhow::Result<Ran> {
            anyhow::bail!("the steps run elsewhere in this test")
        }
        async fn delete_job(&self, _name: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn labelled(&self) -> anyhow::Result<Vec<Labelled>> {
            std::future::pending().await
        }
        async fn quotas(&self) -> anyhow::Result<Vec<Quota>> {
            Ok(vec![])
        }
        async fn run_pods(&self) -> anyhow::Result<Vec<RunPod>> {
            Ok(vec![])
        }
    }

    /// A Keeper with its own health, short waits and the signing pass `sign`.
    fn keeper(
        sign: fn(Arc<App>) -> futures::future::BoxFuture<'static, anyhow::Result<()>>,
    ) -> (&'static crate::health::Health, Keeper) {
        let health: &'static crate::health::Health =
            Box::leak(Box::new(crate::health::Health::new()));
        let keeper = Keeper {
            health,
            step: Duration::from_millis(100),
            pause: Duration::from_millis(20),
            sign,
        };
        (health, keeper)
    }

    /// Wait up to five seconds for `health` to have a stamp later than `after`.
    async fn stamped_after(health: &crate::health::Health, after: std::time::Instant) -> bool {
        let wait = async {
            while health.housekeeping_at() <= after {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), wait)
            .await
            .is_ok()
    }

    fn signs_nothing(_: Arc<App>) -> futures::future::BoxFuture<'static, anyhow::Result<()>> {
        futures::FutureExt::boxed(async { Ok(()) })
    }

    /// A step that never returns (here a reap whose API server does not answer) is cut short, and
    /// housekeeping goes on stamping.
    #[tokio::test]
    async fn a_hung_housekeeping_step_is_cut_short_and_housekeeping_stamps_on() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = temp();
        let settings = crate::kube::spec::test_settings(&root.path().join("work"));
        let kube = KubeExecutor::with(Arc::new(NeverLists), Arc::new(NoStaging), settings);
        let app = Arc::new(crate::testing::app(
            &pool,
            root.path(),
            Arc::new(Stuck),
            Some(Arc::new(kube.unwrap())),
            "M=1",
        ));
        let (health, keeper) = keeper(signs_nothing);
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let began = std::time::Instant::now();
        let house = tokio::spawn(keep_house(app, stopped, false, keeper));
        // The first pass reaps; the reap hangs and is cut short after 100 ms.
        let stamped = stamped_after(health, began + Duration::from_millis(150)).await;
        let _ = stop.send(true);
        house.abort();
        assert!(stamped, "no stamp after the hung reap");
        assert!(health.check().healthy);
    }

    fn signing_panics(_: Arc<App>) -> futures::future::BoxFuture<'static, anyhow::Result<()>> {
        futures::FutureExt::boxed(async { panic!("the signing pass broke") })
    }

    /// A signing pass that never returns holds neither housekeeping nor its stamps, and no second
    /// pass starts beside it, though one is due on every pass.
    #[tokio::test]
    async fn a_hung_signing_pass_does_not_hold_housekeeping() {
        // `Keeper::sign` is a function pointer, which captures nothing, so the count is a static
        // that only this test sees.
        static SIGNING_PASSES: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);
        fn signs_for_ever(_: Arc<App>) -> futures::future::BoxFuture<'static, anyhow::Result<()>> {
            SIGNING_PASSES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            futures::FutureExt::boxed(std::future::pending())
        }
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = temp();
        let mut app = crate::testing::app(&pool, root.path(), Arc::new(Stuck), None, "M=1");
        app.config.head_interval_secs = 0;
        let (health, keeper) = keeper(signs_for_ever);
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let began = std::time::Instant::now();
        let house = tokio::spawn(keep_house(Arc::new(app), stopped, false, keeper));
        let stamped = stamped_after(health, began + Duration::from_millis(200)).await;
        let _ = stop.send(true);
        house.abort();
        assert!(stamped, "housekeeping waited for the signing pass");
        assert_eq!(SIGNING_PASSES.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// A signing pass that panics is counted and shown on `/healthz` under `loop_panics`, and the
    /// worker stays healthy.
    #[tokio::test]
    async fn a_signing_pass_that_panics_shows_on_healthz() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = temp();
        let mut app = crate::testing::app(&pool, root.path(), Arc::new(Stuck), None, "M=1");
        app.config.head_interval_secs = 0;
        let (health, keeper) = keeper(signing_panics);
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let before = crate::metrics::task_panics("signing");
        let house = tokio::spawn(keep_house(Arc::new(app), stopped, false, keeper));
        let shown = async {
            loop {
                let body = health.body(&health.check());
                if body["loop_panics"]["signing"]["count"].as_u64() >= Some(1) {
                    return body;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let body = tokio::time::timeout(Duration::from_secs(5), shown).await;
        let _ = stop.send(true);
        house.abort();
        let body = body.expect("the signing panic is not shown");
        assert_eq!(body["status"], "ok");
        assert_eq!(
            body["loop_panics"]["signing"]["last"],
            "the signing pass broke"
        );
        assert!(crate::metrics::task_panics("signing") > before);
    }

    /// At the end of the grace period the jobs still running are aborted and go back to the queue
    /// without using an attempt, and the work root keeps nothing of runs that are not running. All
    /// of it within the waits that keep a stop under the pod's grace period.
    #[tokio::test]
    async fn the_grace_deadline_puts_jobs_back_and_cleans_the_work_root() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = temp();
        let app = Arc::new(crate::testing::app(
            &pool,
            root.path(),
            Arc::new(Stuck),
            None,
            "M=1",
        ));
        let (_, job) = crate::testing::pair(&pool, "stuck at the deadline").await;
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let (cancel, cancelled) = tokio::sync::watch::channel(false);
        let mut loops = take_jobs(&app, stopped, cancelled);
        let running = async {
            loop {
                let state: String = sqlx::query_scalar("select state from jobs where id = $1")
                    .bind(job)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                if state == "running" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), running)
            .await
            .unwrap();
        let left = app
            .config
            .work_root
            .join(format!("qed-run-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(left.join("build")).unwrap();
        let _ = stop.send(true);
        let began = std::time::Instant::now();
        let late = shut_down(
            &app,
            &mut loops,
            &cancel,
            Duration::from_millis(200),
            std::future::pending(),
            true,
        )
        .await;
        assert!(late, "the stuck job was still running at the deadline");
        assert!(began.elapsed() < Duration::from_secs(25));
        assert!(loops.is_empty());
        let (state, attempts): (String, i32) =
            sqlx::query_as("select state, attempts from jobs where id = $1")
                .bind(job)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((state.as_str(), attempts), ("queued", 0));
        assert!(!left.exists(), "a run directory was left in the work root");
        let runs = std::fs::read_dir(&app.config.work_root)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("qed-run-"))
            .count();
        assert_eq!(runs, 0);
    }
}
