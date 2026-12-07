//! Start the worker, stop taking jobs on a signal, and wait for active jobs.

use std::sync::Arc;
use std::time::Duration;

use qed_core::shutdown::Shutdown;
use qed_worker::{app, config, metrics, signer, trust};
use tokio::sync::watch;
use tokio::task::JoinSet;

/// How long the worker waits for `qed-worker migrate` at start.
const SCHEMA_WAIT: Duration = Duration::from_secs(90);

pub async fn run(config: config::Config, serve: bool) -> anyhow::Result<()> {
    let mut shutdown = Shutdown::listen()?;
    let startup = async {
        // `qed-worker migrate` applies the migrations as the owner; the worker's own role may not
        // (docs/decisions/0016-database-roles.md). It waits for them before it takes jobs.
        let pool = qed_core::db::connect(&config.database_url, 2, 120_000).await?;
        qed_core::db::wait_for_schema(&pool, SCHEMA_WAIT).await?;
        pool.close().await;
        let app = Arc::new(app::App::new(config).await?);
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
    tracing::info!(
        dois = trust.dois.is_some(),
        reviews = trust.reviews.is_some(),
        "trust services"
    );
    if trust.any() {
        background.spawn(trust::trust_loop(app.pool.clone(), trust, stopped.clone()));
    }

    let mut job_loops = JoinSet::new();
    for (class, slots) in &app.config.classes {
        if *slots > 0 {
            job_loops.spawn(app::job_loop(
                app.clone(),
                class.clone(),
                *slots,
                stopped.clone(),
            ));
        }
    }
    tracing::info!(classes = ?app.config.classes, "taking jobs");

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
        tracing::warn!("jobs still running after the grace period will be handled by lease expiry");
        // Tokio's runtime waits for blocking local verification steps on drop. Exit at the
        // deadline so they cannot hold the worker open. The usual lease expiry recovers the jobs.
        std::process::exit(0);
    }
    Ok(())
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
