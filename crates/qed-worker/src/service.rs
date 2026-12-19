//! Start the worker, stop taking jobs on a signal, wait for active jobs, and put back the jobs
//! that are still running when the grace period ends. A loop of the worker that panics stops it
//! the same way, and the process then exits with an error for the kubelet to start it again.

use std::sync::Arc;
use std::time::Duration;

use qed_core::shutdown::Shutdown;
use qed_worker::health::{self, HEALTH, Stop};
use qed_worker::{app, config, metrics, signer, trust};
use tokio::sync::watch;
use tokio::task::JoinSet;

/// How long the worker waits for `qed-worker migrate` at start.
const SCHEMA_WAIT: Duration = Duration::from_secs(90);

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
        HEALTH.stopped(result.as_ref().map_or("error", Stop::marker));
    }
    servers.abort_all();
    // Exit here on every path: on drop, Tokio's runtime waits without limit for blocking tasks,
    // such as a local verification step, and the stop must end within the pod's grace period.
    let code = match &result {
        Ok(Stop::LoopFailed(why)) => {
            tracing::error!(%why, "stopped");
            1
        }
        Ok(stop) => stop.exit_code(),
        Err(error) => {
            tracing::error!(error = %format!("{error:#}"), "stopped");
            1
        }
    };
    std::process::exit(code)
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
    // What this worker verifies with, for the site's identical-input cache (ADR 0055): known to
    // the site before the worker takes a job, then kept current in a loop of its own.
    tokio::select! {
        biased;
        signal = shutdown.wait() => {
            tracing::info!(signal, "stopping during startup");
            return Ok(Stop::Signal(signal));
        }
        () = qed_worker::input_cache::publish_first(&app) => {}
    }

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
    // Housekeeping is the worker's liveness: a panic there stops the worker (`health`).
    let mut core = JoinSet::new();
    core.spawn(app::housekeeping(app.clone(), stopped.clone(), serve));
    // Side loops start again after a panic, and the worker goes on verifying.
    let mut side = JoinSet::new();
    {
        let (app, stopped) = (app.clone(), stopped.clone());
        side.spawn(health::respawning(
            &HEALTH,
            "cache-routes",
            stopped.clone(),
            move || qed_worker::input_cache::publish_loop(app.clone(), stopped.clone()),
        ));
    }
    if app.config.metrics_addr.is_some() {
        let (app, stopped) = (app.clone(), stopped.clone());
        side.spawn(health::respawning(
            &HEALTH,
            "metrics",
            stopped.clone(),
            move || app::metrics_loop(app.clone(), stopped.clone()),
        ));
    }
    if app.registry_packages.is_some() {
        let (app, stopped) = (app.clone(), stopped.clone());
        side.spawn(health::respawning(
            &HEALTH,
            "registry-publication",
            stopped.clone(),
            move || qed_worker::registry_packages::publication_loop(app.clone(), stopped.clone()),
        ));
    }
    if serve && app.registry_packages.is_some() {
        let (app, stopped) = (app.clone(), stopped.clone());
        side.spawn(health::respawning(
            &HEALTH,
            "registry-retry",
            stopped.clone(),
            move || qed_worker::registry_retry::retry_loop(app.clone(), stopped.clone()),
        ));
    }
    tracing::info!(
        dois = trust.dois.is_some(),
        reviews = trust.reviews.is_some(),
        "trust services"
    );
    if trust.any() {
        let (pool, stopped) = (app.pool.clone(), stopped.clone());
        side.spawn(health::respawning(
            &HEALTH,
            "trust",
            stopped.clone(),
            move || trust::trust_loop(pool.clone(), trust.clone(), stopped.clone()),
        ));
    }

    let (cancel, cancelled) = watch::channel(false);
    let mut job_loops = app::take_jobs(&app, stopped.clone(), cancelled);

    let drained = async {
        if serve {
            std::future::pending().await
        } else {
            drain_queue(&app).await
        }
    };
    let why =
        health::wait_for_stop(&HEALTH, shutdown.wait(), &mut job_loops, &mut core, drained).await?;
    let _ = stop.send(true);
    if serve {
        HEALTH.stopped(why.marker());
    }
    let grace_secs = app.config.shutdown_grace_secs;
    match &why {
        Stop::Signal(signal) => tracing::info!(signal, grace_secs, "waiting for running jobs"),
        Stop::LoopFailed(_) => tracing::info!(grace_secs, "waiting for running jobs"),
        Stop::Drained => {}
    }
    app::shut_down(
        &app,
        &mut job_loops,
        &cancel,
        Duration::from_secs(grace_secs),
        serve,
    )
    .await;
    Ok(why)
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
