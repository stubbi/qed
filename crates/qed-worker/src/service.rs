//! Start the worker, stop taking jobs on a signal, wait for active jobs, and put back the jobs
//! that are still running when the grace period ends. A loop of the worker that panics stops it
//! the same way, and the process then exits with an error for the kubelet to start it again.

use std::sync::Arc;
use std::time::Duration;

use qed_core::shutdown::Shutdown;
use qed_worker::health::{self, HEALTH};
use qed_worker::{app, config, metrics, signer, trust};
use tokio::sync::watch;
use tokio::task::JoinSet;

/// How long the worker waits for `qed-worker migrate` at start.
const SCHEMA_WAIT: Duration = Duration::from_secs(90);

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

/// Why the worker stops.
enum Stop {
    Signal(&'static str),
    Drained,
    LoopFailed(String),
}

pub async fn run(config: config::Config, serve: bool) -> anyhow::Result<()> {
    let mut shutdown = Shutdown::listen()?;
    if !serve {
        metrics::worker_started(HEALTH.started_at().timestamp(), &Default::default());
    } else {
        // Only the long-running worker owns its work root and says why it started.
        let start = HEALTH.begin(&config.work_root, &config.worker_id);
        metrics::worker_started(HEALTH.started_at().timestamp(), &start.starts);
        let previous = start.previous.as_ref();
        tracing::info!(
            reason = start.reason,
            previous_worker = previous.map(|m| m.worker.as_str()),
            previous_started_at = ?previous.and_then(|m| m.started_at),
            previous_alive_at = ?previous.and_then(|m| m.alive_at),
            previous_stopped_at = ?previous.and_then(|m| m.stopped_at),
            starts = ?start.starts,
            "worker started"
        );
    }
    // Before the database and the environments: start-up can take minutes, and the kubelet
    // probes from the start. `/healthz` answers 200 until housekeeping is `health::STALE` late.
    let mut servers = JoinSet::new();
    if let Some(addr) = config.metrics_addr.clone() {
        servers.spawn(async move {
            if let Err(error) = metrics::serve(addr, &HEALTH).await {
                tracing::error!(%error, "metrics endpoint stopped");
            }
        });
    }
    if let Some(addr) = config.http_addr.clone() {
        servers.spawn(async move {
            if let Err(error) = metrics::serve_worker_health(addr, &HEALTH).await {
                tracing::error!(%error, "health endpoint stopped");
            }
        });
    }
    let result = serve_until_stopped(config, serve, &mut shutdown).await;
    if serve {
        match &result {
            Ok(Stop::Signal(signal)) => HEALTH.stopped(signal),
            Ok(Stop::Drained) => HEALTH.stopped("drained"),
            Ok(Stop::LoopFailed(_)) => HEALTH.stopped("loop_failed"),
            Err(_) => HEALTH.stopped("error"),
        }
    }
    servers.abort_all();
    match result? {
        Stop::LoopFailed(why) => Err(anyhow::anyhow!("{why}")),
        Stop::Signal(_) | Stop::Drained => Ok(()),
    }
}

async fn serve_until_stopped(
    config: config::Config,
    serve: bool,
    shutdown: &mut Shutdown,
) -> anyhow::Result<Stop> {
    let startup = async {
        // `qed-worker migrate` applies the migrations as the owner; the worker's own role may not
        // (docs/decisions/0016-database-roles.md). It waits for them before it takes jobs.
        let pool = qed_core::db::connect(&config.database_url, 2, 120_000).await?;
        qed_core::db::wait_for_schema(&pool, SCHEMA_WAIT).await?;
        pool.close().await;
        let app = Arc::new(app::App::new(config).await?);
        if serve {
            // Only the authoritative long-running worker reconciles the current
            // public delivery policy. CLI and drain processes cannot overwrite it.
            qed_core::db::package_admission::reconcile_public_package_policy(
                &app.pool,
                app.registry_packages
                    .as_ref()
                    .map(|runtime| &runtime.policy),
            )
            .await?;
        }
        let trust = Arc::new(trust::Trust::from_env(&app.pool)?);
        Ok::<_, anyhow::Error>((app, trust))
    };
    let (app, trust) = tokio::select! {
        biased;
        signal = shutdown.wait() => {
            tracing::info!(signal, "stopping during startup");
            return Ok(Stop::Signal(signal));
        }
        result = startup => result?,
    };

    // The repositories declared in configuration: new or changed ones get a run.
    if serve {
        match qed_worker::declared::enqueue(&app, &app.config.projects).await {
            Ok(n) => tracing::info!(
                declared = app.config.projects.len(),
                queued = n,
                "declared projects stored"
            ),
            Err(error) => tracing::error!(%error, "storing the declared projects failed"),
        }
    }

    let (stop, stopped) = watch::channel(false);
    let mut background = JoinSet::new();
    if app.config.metrics_addr.is_some() {
        background.spawn(app::metrics_loop(app.clone(), stopped.clone()));
    }
    background.spawn(app::housekeeping(app.clone(), stopped.clone(), serve));
    if app.registry_packages.is_some() {
        background.spawn(qed_worker::registry_packages::publication_loop(
            app.clone(),
            stopped.clone(),
        ));
    }
    if serve && app.registry_packages.is_some() {
        background.spawn(qed_worker::registry_retry::retry_loop(
            app.clone(),
            stopped.clone(),
        ));
    }
    tracing::info!(
        dois = trust.dois.is_some(),
        reviews = trust.reviews.is_some(),
        "trust services"
    );
    if trust.any() {
        background.spawn(trust::trust_loop(app.pool.clone(), trust, stopped.clone()));
    }

    let (cancel, cancelled) = watch::channel(false);
    let mut job_loops = app::take_jobs(&app, stopped.clone(), cancelled);

    let why = {
        let drained = async {
            if serve {
                std::future::pending().await
            } else {
                drain_queue(&app).await
            }
        };
        tokio::select! {
            biased;
            signal = shutdown.wait() => Stop::Signal(signal),
            why = health::first_panic(&mut job_loops) => Stop::LoopFailed(why),
            why = health::first_panic(&mut background) => Stop::LoopFailed(why),
            result = drained => {
                result?;
                Stop::Drained
            }
        }
    };
    let _ = stop.send(true);
    if serve {
        HEALTH.stopped(match &why {
            Stop::Signal(signal) => signal,
            Stop::LoopFailed(_) => "loop_failed",
            Stop::Drained => "drained",
        });
    }
    let grace_secs = app.config.shutdown_grace_secs;
    match &why {
        Stop::Signal(signal) => tracing::info!(signal, grace_secs, "waiting for running jobs"),
        Stop::LoopFailed(why) => {
            metrics::task_panicked("loop");
            HEALTH.fail(why.clone());
            tracing::error!(%why, grace_secs, "a loop of the worker panicked; the worker stops");
        }
        Stop::Drained => {}
    }

    let drained = async {
        while let Some(result) = job_loops.join_next().await {
            if let Err(error) = result {
                tracing::error!(%error, "job loop stopped unexpectedly");
            }
        }
    };
    if tokio::time::timeout(Duration::from_secs(grace_secs), drained)
        .await
        .is_err()
    {
        tracing::warn!("jobs still running after the grace period go back to the queue");
        let _ = cancel.send(true);
        let _ = tokio::time::timeout(ABORT_WAIT, async {
            while job_loops.join_next().await.is_some() {}
        })
        .await;
        release(&app).await;
        if serve {
            clean(&app).await;
        }
        // Tokio's runtime waits for blocking local verification steps on drop. Exit at the
        // deadline so they cannot hold the worker open.
        let code = match &why {
            Stop::LoopFailed(why) => {
                HEALTH.stopped("loop_failed");
                tracing::error!(%why, "stopped");
                1
            }
            Stop::Signal(signal) => {
                HEALTH.stopped(signal);
                0
            }
            Stop::Drained => 0,
        };
        std::process::exit(code);
    }
    release(&app).await;
    if serve {
        clean(&app).await;
    }
    Ok(why)
}

/// Remove the run directories and staged archives in the work root whose runs are not running
/// now: those of jobs aborted at the deadline, whose tasks may not have removed them.
async fn clean(app: &app::App) {
    match tokio::time::timeout(
        CLEAN_WAIT,
        app::clean_work_root(app, std::time::SystemTime::now()),
    )
    .await
    {
        Ok(Ok(left)) => left.log("this worker"),
        Ok(Err(error)) => {
            tracing::warn!(error = %format!("{error:#}"), "removing what runs left in the work root failed")
        }
        Err(_) => tracing::warn!("removing what runs left in the work root took too long"),
    }
}

/// Put back the jobs this worker still holds, without using their attempts, and remove what their
/// runs left in the cluster, so that the next worker finds the quota free. What fails here the
/// lease expiry and the next worker's reaper recover.
async fn release(app: &app::App) {
    match tokio::time::timeout(RELEASE_WAIT, app::release_held(app, STOPPED)).await {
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
    match tokio::time::timeout(REAP_WAIT, app::reap(app, k)).await {
        Ok(Ok(n)) => tracing::info!(removed = n, "removed the Jobs and volumes of those runs"),
        Ok(Err(error)) => {
            tracing::warn!(error = %format!("{error:#}"), "removing the Jobs and volumes of those runs failed")
        }
        Err(_) => tracing::warn!("removing the Jobs and volumes of those runs took too long"),
    }
}

async fn drain_queue(app: &app::App) -> anyhow::Result<()> {
    let enabled: Vec<_> = app
        .config
        .classes
        .iter()
        .filter(|(_, slots)| **slots > 0)
        .map(|(class, _)| class.clone())
        .collect();
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let left: i64 = sqlx::query_scalar(
            "select count(*) from jobs where state in ('queued', 'running') and (state = 'running' or cost_class = any($1))",
        )
        .bind(&enabled)
        .fetch_one(&app.pool)
        .await?;
        if left == 0 {
            signer::sign_and_anchor(app).await?;
            return Ok(());
        }
    }
}
