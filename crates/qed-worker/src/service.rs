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
    // `/readyz` waits for the job loops to reach the queue.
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
    // Read before anything starts, so that a wrong value stops the worker at once.
    let export_checks = qed_core::export_check::Serving::from_env()?;
    // Read only when a check may run, so that a setting for checks never stops a worker that
    // runs none.
    let check_runs = if export_checks.is_off() {
        0
    } else {
        qed_worker::check_run::runs_at_once(&|name| std::env::var(name).ok())?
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

    // Check table mounts before any queue loop starts. Hashing a full library can take seconds.
    let checker = if export_checks.is_off() {
        None
    } else {
        let worker = app.clone();
        let prepare = tokio::task::spawn_blocking(move || {
            qed_worker::check_run::Checker::of_app(&worker, export_checks)
        });
        tokio::select! {
            biased;
            signal = shutdown.wait() => return Ok(Stop::Signal(signal)),
            result = prepare => Some(result??),
        }
    };

    // The repositories declared in configuration: new or changed ones get a run.
    if serve {
        // A stop while the database is slow must still precede the first claim.
        let declared = tokio::select! {
            biased;
            signal = shutdown.wait() => {
                tracing::info!(signal, "stopping while declaring projects");
                return Ok(Stop::Signal(signal));
            }
            result = qed_worker::declared::enqueue(&app, &app.config.projects) => result,
        };
        match declared {
            Ok(n) => tracing::info!(
                declared = app.config.projects.len(),
                queued = n,
                "declared projects stored"
            ),
            Err(error) => tracing::error!(%error, "storing the declared projects failed"),
        }
    }

    // A stop ends the claims at once, and with them the side loops that start work of their own:
    // registry publication and recapture, DOIs and paid reviews. Each finishes what it started and
    // starts nothing more. Housekeeping and the metrics go on while the jobs that run drain, which
    // may take minutes in production (stubbi/cloud deploy/apps/qed/worker.yaml): `/healthz`, the
    // queue snapshot the alerts read, the lease expiry and the reaper stay current until the
    // worker puts back what still runs.
    let (stop_claims, claims_stopped) = watch::channel(false);
    let (stop, stopped) = watch::channel(false);
    // Housekeeping is the worker's liveness: a panic there stops the worker (`health`).
    let mut core = JoinSet::new();
    core.spawn(app::housekeeping(app.clone(), stopped.clone(), serve));
    // Side loops start again after a panic, and the worker goes on verifying.
    let mut side = JoinSet::new();
    {
        let (app, stopped) = (
            app.clone(),
            side_stop("cache-routes", &claims_stopped, &stopped),
        );
        side.spawn(health::respawning(
            &HEALTH,
            "cache-routes",
            stopped.clone(),
            move || qed_worker::input_cache::publish_loop(app.clone(), stopped.clone()),
        ));
    }
    if app.config.metrics_addr.is_some() {
        let (app, stopped) = (app.clone(), side_stop("metrics", &claims_stopped, &stopped));
        side.spawn(health::respawning(
            &HEALTH,
            "metrics",
            stopped.clone(),
            move || app::metrics_loop(app.clone(), stopped.clone()),
        ));
    }
    if app.registry_packages.is_some() {
        let (app, stopped) = (
            app.clone(),
            side_stop("registry-publication", &claims_stopped, &stopped),
        );
        side.spawn(health::respawning(
            &HEALTH,
            "registry-publication",
            stopped.clone(),
            move || qed_worker::registry_packages::publication_loop(app.clone(), stopped.clone()),
        ));
    }
    if serve && app.registry_packages.is_some() {
        let (app, stopped) = (
            app.clone(),
            side_stop("registry-retry", &claims_stopped, &stopped),
        );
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
        let (pool, stopped) = (
            app.pool.clone(),
            side_stop("trust", &claims_stopped, &stopped),
        );
        side.spawn(health::respawning(
            &HEALTH,
            "trust",
            stopped.clone(),
            move || trust::trust_loop(pool.clone(), trust.clone(), stopped.clone()),
        ));
    }

    let (cancel, cancelled) = watch::channel(false);
    let (mut job_loops, rooms) =
        app::take_jobs_with_room(&app, claims_stopped.clone(), cancelled.clone());
    // Checks of submitted exports, only where `QED_EXPORT_CHECKS` names an environment (ADR 0056).
    qed_worker::check_run::start(
        &app,
        checker,
        check_runs,
        rooms,
        claims_stopped,
        cancelled,
        &mut job_loops,
    );

    let drained = async {
        if serve {
            std::future::pending().await
        } else {
            drain_queue(&app).await
        }
    };
    let why =
        health::wait_for_stop(&HEALTH, shutdown.wait(), &mut job_loops, &mut core, drained).await?;
    let _ = stop_claims.send(true);
    if serve {
        HEALTH.stopped(why.marker());
    }
    let grace_secs = grace_secs(&why, app.config.shutdown_grace_secs);
    match &why {
        Stop::Signal(signal) => tracing::info!(signal, grace_secs, "waiting for running jobs"),
        Stop::LoopFailed(_) => tracing::info!(grace_secs, "waiting for running jobs"),
        Stop::Drained => {}
    }
    // A second signal, or the first after a loop failed or the queue drained, ends the wait.
    let cut_short = async {
        let signal = shutdown.wait().await;
        tracing::warn!(signal, "the wait for running jobs is cut short");
    };
    app::shut_down(
        &app,
        &mut job_loops,
        &cancel,
        Duration::from_secs(grace_secs),
        cut_short,
        serve,
    )
    .await;
    let _ = stop.send(true);
    Ok(why)
}

/// Whether the side loop `name` ([`health::SIDE_LOOPS`]) starts work of its own, which a stop must
/// not begin anew while the jobs drain: a paid review, a DOI or a package publication started then
/// could be cut off at the exit and done again by the next worker.
fn starts_work(name: &str) -> bool {
    match name {
        "registry-publication" | "registry-retry" | "trust" => true,
        // The metrics read what the alerts need, also while the jobs drain; signing is a pass of
        // housekeeping, which goes on too.
        "metrics" | "signing" | "cache-routes" => false,
        other => unreachable!("side loop {other} is not classified"),
    }
}

/// The stop that ends the side loop `name`: the claims' when it starts work ([`starts_work`]),
/// else the process's.
fn side_stop(
    name: &str,
    claims_stopped: &watch::Receiver<bool>,
    stopped: &watch::Receiver<bool>,
) -> watch::Receiver<bool> {
    if starts_work(name) {
        claims_stopped.clone()
    } else {
        stopped.clone()
    }
}

/// How long a stop waits for the jobs that run. A signal waits the configured grace, which
/// production sets long enough for a run that had just started. A loop that failed leaves the
/// worker unable to go on, and the kubelet starts the container again: it waits at most
/// [`LOOP_FAILED_GRACE_SECS`], so that the next worker claims again soon.
fn grace_secs(why: &Stop, configured: u64) -> u64 {
    match why {
        Stop::LoopFailed(_) => configured.min(LOOP_FAILED_GRACE_SECS),
        Stop::Signal(_) | Stop::Drained => configured,
    }
}

/// The wait for running jobs after a loop failed: the grace's default.
const LOOP_FAILED_GRACE_SECS: u64 = 25;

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

#[cfg(test)]
mod tests {
    use super::*;

    /// 19 Dec 2026 review of stubbi/qed#366: through a drain of minutes the trust loop and the
    /// registry publication went on starting batches, which the exit then cut off; a review could
    /// be paid for twice. They stop with the claims, the metrics only with the process.
    #[test]
    fn side_loops_that_start_work_stop_with_the_claims() {
        let (claims, claims_stopped) = watch::channel(false);
        let (_exit, stopped) = watch::channel(false);
        for name in health::SIDE_LOOPS {
            let _ = starts_work(name);
        }
        for name in ["registry-publication", "registry-retry", "trust"] {
            let until = side_stop(name, &claims_stopped, &stopped);
            claims.send_replace(false);
            claims.send_replace(true);
            assert!(*until.borrow(), "{name} goes on after the claims stopped");
        }
        claims.send_replace(false);
        let metrics = side_stop("metrics", &claims_stopped, &stopped);
        claims.send_replace(true);
        assert!(!*metrics.borrow(), "the metrics stop with the claims");
    }

    #[test]
    fn a_failed_loop_waits_the_short_grace_and_a_signal_the_configured_one() {
        assert_eq!(grace_secs(&Stop::LoopFailed("panic".into()), 1200), 25);
        assert_eq!(grace_secs(&Stop::LoopFailed("panic".into()), 10), 10);
        assert_eq!(grace_secs(&Stop::Signal("SIGTERM"), 1200), 1200);
        assert_eq!(grace_secs(&Stop::Signal("SIGINT"), 1200), 1200);
        assert_eq!(grace_secs(&Stop::Drained, 1200), 1200);
    }
}
