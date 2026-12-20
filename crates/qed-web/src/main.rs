//! `qed-web`: serve the site. `qed-web server-json` prints the MCP Registry record instead.

use std::sync::Arc;

use qed_web::{config::Config, state::AppState};
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::{Layer, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if let Some("--version" | "-V") = std::env::args().nth(1).as_deref() {
        println!("{}", qed_core::build::BuildInfo::current().line("qed-web"));
        return Ok(());
    }
    // The MCP Registry record needs only the origin: no database, and no secret.
    if std::env::args().nth(1).as_deref() == Some("server-json") {
        let origin = Config::origin_from_env();
        println!(
            "{}",
            serde_json::to_string_pretty(&qed_web::mcp::server_json(&origin))?
        );
        return Ok(());
    }
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sqlx=warn".into()),
        )
        .with(tracing_subscriber::fmt::layer().with_filter(filter_fn(log_without_mcp_payloads)))
        .init();
    let mut shutdown = qed_core::shutdown::Shutdown::listen()?;
    let cfg = Config::from_env()?;
    let db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(16)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect(&cfg.database_url)
        .await?;
    // The site does not migrate: `qed-worker migrate` does, as the database owner
    // (docs/decisions/0016-database-roles.md). It waits for the schema this binary was built for.
    tokio::select! {
        biased;
        signal = shutdown.wait() => {
            tracing::info!(signal, "stopping while waiting for the schema");
            return Ok(());
        }
        ready = qed_core::db::wait_for_schema(&db, std::time::Duration::from_secs(90)) => ready?,
    }
    let fixtures: bool = sqlx::query_scalar(
        "select exists (select 1 from verifications where attestation->>'fixture' = 'true')",
    )
    .fetch_one(&db)
    .await
    .unwrap_or(false);
    if cfg.production && fixtures {
        anyhow::bail!(
            "refusing to start: QED_ENV is production and the database holds development fixtures written by qed-seed"
        );
    }
    let bind = cfg.bind;
    let metrics_bind = cfg.metrics_bind;
    let blobs: Option<Arc<dyn qed_core::blob::BlobStore>> = match &cfg.blobs {
        Some(qed_web::config::Blobs::S3 {
            bucket,
            region,
            endpoint,
            prefix,
        }) => Some(Arc::new(qed_core::blob::S3BlobStore::new(
            bucket,
            region,
            endpoint.as_deref(),
            prefix,
        )?)),
        Some(qed_web::config::Blobs::Local(dir)) => {
            Some(Arc::new(qed_core::blob::LocalBlobStore::new(dir)))
        }
        None => None,
    };
    let registry_packages = qed_web::packages::RegistryServing::from_values(db.clone(), &|name| {
        std::env::var(name).ok()
    })?;
    let export_checks = cfg.export_checks.clone();
    let export_uploads = cfg.export_uploads;
    let mut state = AppState::new(db, cfg);
    state.registry_packages = registry_packages;
    if !export_checks.is_off() {
        // Checks of submitted exports (ADR 0056) store exports and sources in the blob store.
        match &blobs {
            Some(store) => {
                tracing::info!(environments = ?export_checks.environments().collect::<Vec<_>>(), "taking checks of submitted exports");
                state.checks = qed_web::checks::Checks::on(export_checks, store.clone());
                state.checks.set_upload_slots(export_uploads);
            }
            None => tracing::warn!(
                "QED_EXPORT_CHECKS names environments, but no blob store is configured (QED_ARTIFACTS_BUCKET or QED_BLOB_DIR); checks of submitted exports stay off"
            ),
        }
    }
    if let Some(b) = blobs {
        state = state.with_blobs(b);
    }
    let st = Arc::new(state);
    st.set_fixtures(fixtures);
    if let Err(e) = st.refresh_log_keys().await {
        tracing::warn!(error = %e, "reading the published log keys failed");
    }
    tokio::spawn(qed_web::live::listen(st.db.clone(), st.changes.clone()));
    tokio::spawn(refresh_summaries(st.clone()));
    tokio::spawn(index_shapes(st.clone()));
    tokio::spawn(qed_web::seo::send_changed_pages(st.clone()));
    tokio::spawn(sweep_check_uploads(st.clone()));
    if let Some(addr) = metrics_bind {
        let internal = qed_web::internal_app(st.clone());
        let listener = tokio::net::TcpListener::bind(addr).await?;
        tracing::info!(%addr, "qed-web metrics and internal hooks listening");
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, internal).await {
                tracing::error!(error = %e, "the metrics listener stopped");
            }
        });
    }
    let changes = Arc::clone(&st.changes);
    let check_tasks = Arc::clone(&st.checks.tasks);
    let app = qed_web::app(st);
    let listener = tokio::net::TcpListener::bind(bind).await?;
    tracing::info!(%bind, fixtures, "qed-web listening");
    // A connection whose client takes nothing of its response for a minute is closed.
    qed_web::send_timeout::serve(
        listener,
        qed_web::send_timeout::SEND_TIMEOUT,
        app,
        async move {
            let signal = shutdown.wait().await;
            tracing::info!(signal, "finishing open requests");
            // Event streams would keep the process up to 30 minutes; they end now, and their
            // pages ask as before.
            changes.stop();
        },
    )
    .await?;
    // A check made and not yet recorded (its Idempotency-Key, its batch item) is finished, so a
    // resend does not make it again; a batch makes no further item.
    if !check_tasks.wait(qed_web::checks::TASKS_GRACE).await {
        tracing::warn!("stopping while checks were still being made and recorded");
    }
    Ok(())
}

/// Hourly, release the quota of abandoned items even if checks have since been disabled.
/// While checks are on, every replica can also clean up unused uploads and old keys.
async fn sweep_check_uploads(st: Arc<AppState>) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
    loop {
        tick.tick().await;
        match qed_core::db::checks::sweep(&st.db, st.checks.any()).await {
            Ok(swept) => tracing::info!(
                exports = swept.exports,
                keys = swept.requests,
                expired_items = swept.expired_items,
                "swept check requests"
            ),
            Err(e) => tracing::warn!(error = %e, "sweeping check requests failed"),
        }
    }
}

/// Recompute the summary views behind every count on the site, now and then every
/// `QED_STATS_REFRESH_SECS` (300 by default), and the use counts hourly. One replica does it at a
/// time. Each round also deletes the search counts of `/explore` that are older than 8 days.
async fn refresh_summaries(st: Arc<AppState>) {
    let every = std::env::var("QED_STATS_REFRESH_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v >= 10)
        .unwrap_or(300);
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(every));
    // How often uses are counted again: hourly, as they read every listed declaration.
    let slow_every = (3600 / every).max(1);
    let mut ticks: u64 = 0;
    loop {
        tick.tick().await;
        if ticks.is_multiple_of(slow_every) {
            let started = std::time::Instant::now();
            match qed_core::read::stats::refresh_slow(&st.db).await {
                Ok(true) => tracing::info!(
                    seconds = started.elapsed().as_secs_f64(),
                    "use counts refreshed"
                ),
                Ok(false) => tracing::debug!("another process is counting uses"),
                Err(e) => tracing::warn!(error = %e, "counting uses failed"),
            }
        }
        ticks += 1;
        if let Err(e) = qed_core::read::explore::forget_old_searches(&st.db).await {
            tracing::warn!(error = %e, "deleting old search counts failed");
        }
        let started = std::time::Instant::now();
        if let Err(e) = st.refresh_log_keys().await {
            tracing::warn!(error = %e, "reading the published log keys failed");
        }
        match qed_core::read::stats::refresh(&st.db).await {
            Ok(true) => tracing::info!(
                seconds = started.elapsed().as_secs_f64(),
                "summary views refreshed"
            ),
            Ok(false) => tracing::debug!("another process is refreshing the summary views"),
            Err(e) => tracing::warn!(error = %e, "refreshing the summary views failed"),
        }
    }
}

/// How often the shape index computes the queued shapes.
const SHAPES_EVERY: std::time::Duration = std::time::Duration::from_secs(10);

/// How often the shape index queues again the rows an older shape computed. During a rolling
/// update the replicas of the release before go on computing queued rows with their own, older
/// shape, after this replica started.
const STALE_SHAPES_EVERY: std::time::Duration = std::time::Duration::from_secs(3600);

/// Whether pass `pass` of [`index_shapes`] queues the older rows again: the first, then hourly.
fn requeues_stale_shapes(pass: u64) -> bool {
    pass.is_multiple_of(STALE_SHAPES_EVERY.as_secs() / SHAPES_EVERY.as_secs())
}

/// Keep the statement shape index current (`qed_core::read::shapes`): every 10 seconds compute the
/// queued shapes, 2,000 at a time, and at start and then hourly first queue again the rows an
/// older shape computed.
async fn index_shapes(st: Arc<AppState>) {
    let mut tick = tokio::time::interval(SHAPES_EVERY);
    let mut passes: u64 = 0;
    loop {
        tick.tick().await;
        if requeues_stale_shapes(passes) {
            match qed_core::read::shapes::requeue_stale(&st.db).await {
                Ok(0) => {}
                Ok(n) => {
                    tracing::info!(rows = n, "statement shapes queued again for a newer shape")
                }
                Err(e) => tracing::warn!(error = %e, "queueing older statement shapes failed"),
            }
        }
        passes += 1;
        loop {
            match qed_core::read::shapes::index_pending(&st.db, 2000).await {
                Ok(0) => break,
                Ok(n) => tracing::debug!(rows = n, "statement shapes computed"),
                Err(e) => {
                    tracing::warn!(error = %e, "computing statement shapes failed");
                    break;
                }
            }
        }
    }
}

// The SDK logs entire tool arguments and results at debug and trace. The request can
// contain unpublished source even when an operator enables detailed diagnostics.
fn log_without_mcp_payloads(metadata: &tracing::Metadata<'_>) -> bool {
    let target = metadata.target();
    !(matches!(
        *metadata.level(),
        tracing::Level::DEBUG | tracing::Level::TRACE,
    ) && (target == "rmcp" || target.starts_with("rmcp::")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape index queues the rows an older shape computed again at start and then every
    /// hour, so that rows an older replica computed during a rolling update do not keep the older
    /// shape.
    #[test]
    fn stale_shapes_are_queued_again_hourly() {
        let hourly = STALE_SHAPES_EVERY.as_secs() / SHAPES_EVERY.as_secs();
        assert_eq!(hourly, 360);
        assert!(requeues_stale_shapes(0));
        assert!(!requeues_stale_shapes(1));
        assert!(!requeues_stale_shapes(hourly - 1));
        assert!(requeues_stale_shapes(hourly));
        assert!(!requeues_stale_shapes(hourly + 1));
        assert!(requeues_stale_shapes(2 * hourly));
    }

    #[test]
    fn diagnostics_skip_mcp_payloads() {
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::sink)
                .with_filter(filter_fn(log_without_mcp_payloads)),
        );
        tracing::subscriber::with_default(subscriber, || {
            assert!(!tracing::enabled!(target: "rmcp::service", tracing::Level::DEBUG));
            assert!(!tracing::enabled!(target: "rmcp::service", tracing::Level::TRACE));
            assert!(tracing::enabled!(target: "rmcp::service", tracing::Level::WARN));
            assert!(tracing::enabled!(target: "qed_web::native", tracing::Level::DEBUG));
        });
    }
}
