//! Start the worker, stop taking jobs on a signal, wait for active jobs, and put back the jobs
//! that are still running when the grace period ends.

use std::sync::Arc;
use std::time::Duration;

use qed_core::shutdown::Shutdown;
use qed_worker::{app, config, metrics, signer, trust};
use tokio::sync::watch;
use tokio::task::JoinSet;

/// How long the worker waits for `qed-worker migrate` at start.
const SCHEMA_WAIT: Duration = Duration::from_secs(90);

/// After the grace period: for aborted job tasks to return, to put their jobs back, and to remove
/// what their runs left in the cluster. With the default grace of 25 s the worker is gone within
/// 45 s, before the kubelet's 60 s (stubbi/cloud deploy/apps/qed/worker.yaml).
const ABORT_WAIT: Duration = Duration::from_secs(5);
const RELEASE_WAIT: Duration = Duration::from_secs(5);
const REAP_WAIT: Duration = Duration::from_secs(10);

/// Why a job went back when its worker stopped.
const STOPPED: &str = "the worker stopped before the run ended; the run starts again";

pub async fn run(config: config::Config, serve: bool) -> anyhow::Result<()> {
    let mut shutdown = Shutdown::listen()?;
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
            return Ok(());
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
    if let Some(addr) = app.config.metrics_addr.clone() {
        background.spawn(async move {
            if let Err(error) = metrics::serve(addr).await {
                tracing::error!(%error, "metrics endpoint stopped");
            }
        });
        background.spawn(app::metrics_loop(app.clone(), stopped.clone()));
    }
    if let Some(addr) = app.config.http_addr.clone() {
        background.spawn(async move {
            if let Err(error) = metrics::serve_health(addr).await {
                tracing::error!(%error, "health endpoint stopped");
            }
        });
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

    let signal = if serve {
        Some(shutdown.wait().await)
    } else {
        tokio::select! {
            biased;
            signal = shutdown.wait() => Some(signal),
            result = drain_queue(&app) => {
                result?;
                None
            }
        }
    };
    let _ = stop.send(true);
    let grace_secs = app.config.shutdown_grace_secs;
    if let Some(signal) = signal {
        tracing::info!(signal, grace_secs, "waiting for running jobs");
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
        // Tokio's runtime waits for blocking local verification steps on drop. Exit at the
        // deadline so they cannot hold the worker open.
        std::process::exit(0);
    }
    release(&app).await;
    Ok(())
}

/// Put back the jobs this worker still holds, without using their attempts, and remove what their
/// runs left in the cluster, so that the next worker finds the quota free. What fails here the
/// lease expiry and the next worker's reaper recover.
async fn release(app: &app::App) {
    let worker = &app.config.worker_id;
    match tokio::time::timeout(
        RELEASE_WAIT,
        qed_core::db::jobs::release_held(&app.pool, worker, STOPPED),
    )
    .await
    {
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
    let parked: Vec<_> = app
        .config
        .classes
        .iter()
        .filter(|(_, slots)| **slots == 0)
        .map(|(class, _)| class.clone())
        .collect();
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let left: i64 = sqlx::query_scalar(
            "select count(*) from jobs where state in ('queued', 'running') and not (cost_class = any($1) and state = 'queued')",
        )
        .bind(&parked)
        .fetch_one(&app.pool)
        .await?;
        if left == 0 {
            signer::sign_and_anchor(app).await?;
            return Ok(());
        }
    }
}
