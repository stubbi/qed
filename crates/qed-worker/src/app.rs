//! The worker's adapters, chosen once at start-up, and its loops.

use std::collections::HashSet;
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
}

impl App {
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
                let k = Arc::new(crate::kube::KubeExecutor::new(&config).await?);
                kube = Some(k.clone());
                k
            }
            other => anyhow::bail!("unknown QED_EXECUTOR {other:?}; use local or kube"),
        };
        let signer = log_signer(&config)?;
        let rekor = transparency_log(&config)?;
        Ok(App {
            pool,
            config,
            environments,
            executor,
            kube,
            blobs,
            signer,
            rekor,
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

/// Take and run jobs of `class` until `stop`, `slots` at a time, and verify jobs only while the
/// latest `room` (`crate::room`) has a place for their runs. Wait for the jobs already claimed
/// before returning, or abort them once `cancel` is set: the caller then puts them back.
pub async fn job_loop(
    app: Arc<App>,
    class: String,
    slots: usize,
    mut stop: tokio::sync::watch::Receiver<bool>,
    mut cancel: tokio::sync::watch::Receiver<bool>,
    room: tokio::sync::watch::Receiver<Option<u32>>,
) {
    let mut running = JoinSet::new();
    let kinds = vec![
        "verify".to_string(),
        "ingest".to_string(),
        "sweep".to_string(),
    ];
    while slots > 0 && !*stop.borrow() {
        while let Some(result) = running.try_join_next() {
            report_job_exit(result);
        }
        if running.len() == slots {
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                Some(result) = running.join_next() => report_job_exit(result),
            }
            continue;
        }
        if *stop.borrow() {
            break;
        }
        let budget = (*room.borrow()).map(i64::from);
        // Let a claim already sent to Postgres return its result. It may have set a lease.
        let delay = match jobs::claim_within(
            &app.pool,
            &app.config.worker_id,
            &kinds,
            std::slice::from_ref(&class),
            app.config.lease_secs,
            budget,
        )
        .await
        {
            Ok(Some(job)) => {
                running.spawn(run_job(app.clone(), job));
                continue;
            }
            Ok(None) => Duration::from_secs(2),
            Err(error) => {
                tracing::warn!(%error, "claiming a job failed");
                Duration::from_secs(5)
            }
        };
        tokio::select! {
            _ = stop.changed() => break,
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
    let result = match job.kind.as_str() {
        "verify" => crate::verify::run(&app, &job).await,
        "sweep" => crate::sweep::run(&app, &job).await,
        other => Err(anyhow::anyhow!("unknown job kind {other}")),
    };
    if let Err(error) = result {
        let error = format!("{error:#}");
        tracing::warn!(job = %job.id, kind = %job.kind, %error, "job failed");
        if let Err(error) = jobs::fail(&app.pool, job.id, &app.config.worker_id, &error).await {
            tracing::error!(%error, "recording a job failure failed");
        }
    }
}

/// The runs that are running, by id.
async fn running_runs(pool: &sqlx::PgPool) -> anyhow::Result<HashSet<String>> {
    Ok(
        sqlx::query_scalar("select id::text from runs where state = 'running'")
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect(),
    )
}

/// Delete the Jobs and volumes of runs that are not running: what a worker that stopped mid-run
/// left behind. A run's own end deletes them first.
pub async fn reap(app: &App, k: &crate::kube::KubeExecutor) -> anyhow::Result<usize> {
    k.reap(|| running_runs(&app.pool)).await
}

/// Measure what the claim quota leaves for runs every ten seconds, until `stop`, and send it to
/// the job loops. `known`: whether the measurement before this loop succeeded. `None` (no quota on claims, or one the worker may not read) leaves leasing
/// unlimited; the wait for room then keeps refused runs from using attempts.
pub async fn room_loop(
    app: Arc<App>,
    k: Arc<crate::kube::KubeExecutor>,
    room: tokio::sync::watch::Sender<Option<u32>>,
    mut known: bool,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    let mut poll = tokio::time::interval(Duration::from_secs(10));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    poll.tick().await;
    while !*stop.borrow() {
        tokio::select! {
            _ = poll.tick() => {
                known = measure_room(&app, &k, &room, known).await;
            }
            result = stop.changed() => {
                if result.is_err() {
                    return;
                }
            }
        }
    }
}

/// Measure the room once and send it. Returns whether it is known now; a change is logged once.
pub async fn measure_room(
    app: &App,
    k: &crate::kube::KubeExecutor,
    room: &tokio::sync::watch::Sender<Option<u32>>,
    was_known: bool,
) -> bool {
    match k.room(|| running_runs(&app.pool)).await {
        Ok(measured) => {
            crate::metrics::room(measured);
            room.send_replace(measured.map(|r| r.runs()));
            if !was_known && measured.is_some() {
                tracing::info!(room = ?measured, "the claim quota can be read again");
            }
            measured.is_some()
        }
        // A failed read keeps the last measurement: one slow answer should not lift the limit.
        Err(error) => {
            if room.borrow().is_none() {
                crate::metrics::room(None);
            }
            if was_known {
                tracing::warn!(error = %format!("{error:#}"),
                    "reading the claim quota failed; leasing keeps the last room it measured");
            }
            false
        }
    }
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
                if let Err(error) = crate::metrics::refresh(&app.pool, &classes).await {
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

/// How often housekeeping removes what ended runs left in the cluster.
const REAP_INTERVAL: Duration = Duration::from_secs(60);

/// Release expired leases every 15 seconds, sign the log head when due, and remove what ended runs
/// left in the cluster every minute. `sweeps`: also queue the re-verification sweeps that are due
/// (`serve` does; `drain`, which stops when the queue is empty, does not).
pub async fn housekeeping(app: Arc<App>, stop: tokio::sync::watch::Receiver<bool>, sweeps: bool) {
    let mut last_sign =
        std::time::Instant::now() - Duration::from_secs(app.config.head_interval_secs);
    let mut last_reap = std::time::Instant::now() - REAP_INTERVAL;
    loop {
        if *stop.borrow() {
            break;
        }
        match jobs::release_expired(&app.pool).await {
            Ok(n) if n > 0 => tracing::info!(released = n, "released jobs whose lease ran out"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "releasing expired leases failed"),
        }
        if last_sign.elapsed() >= Duration::from_secs(app.config.head_interval_secs) {
            last_sign = std::time::Instant::now();
            if let Err(e) = crate::signer::sign_and_anchor(&app).await {
                tracing::warn!(error = %format!("{e:#}"), "signing the log head failed");
            }
        }
        if sweeps {
            match crate::sweep::schedule(&app).await {
                Ok(n) if n > 0 => tracing::info!(queued = n, "re-verification sweeps queued"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %format!("{e:#}"), "queueing sweeps failed"),
            }
        }
        if let Some(k) = &app.kube
            && last_reap.elapsed() >= REAP_INTERVAL
        {
            last_reap = std::time::Instant::now();
            match reap(&app, k).await {
                Ok(n) if n > 0 => {
                    tracing::info!(removed = n, "removed Jobs and volumes of runs that ended")
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), "reaping Jobs and volumes failed")
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}
