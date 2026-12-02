//! `qed-web`: serve the site. `qed-web server-json` prints the MCP Registry record instead.

use std::net::SocketAddr;
use std::sync::Arc;

use qed_web::{config::Config, pisa, state::AppState};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sqlx=warn".into()),
        )
        .init();
    let cfg = Config::from_env()?;
    if std::env::args().nth(1).as_deref() == Some("server-json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&qed_web::mcp::server_json(&cfg.origin))?
        );
        return Ok(());
    }
    let db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(16)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect(&cfg.database_url)
        .await?;
    let fixtures: i64 = sqlx::query_scalar(
        "select count(*) from verifications where attestation->>'fixture' = 'true'",
    )
    .fetch_one(&db)
    .await
    .unwrap_or(0);
    if cfg.production && fixtures > 0 {
        anyhow::bail!(
            "refusing to start: QED_ENV is production and the database holds {fixtures} development fixtures written by qed-seed"
        );
    }
    // The fake PISA searches the names of listed theorems; the real one has its own index.
    let names: Vec<(String, String)> = if cfg.pisa_url.is_none() {
        sqlx::query_as("select t.name, coalesce(d.type_text, '') from theorems t left join declarations d on d.id = t.latest_declaration_id where t.status in ('verified', 'conditional') limit 50000")
            .fetch_all(&db)
            .await
            .unwrap_or_default()
    } else {
        vec![]
    };
    let pisa = pisa::from_config(cfg.pisa_url.as_deref(), names);
    let bind = cfg.bind;
    let st = Arc::new(AppState::new(db, cfg, pisa));
    st.set_fixtures(fixtures > 0);
    let app = qed_web::app(st);
    let listener = tokio::net::TcpListener::bind(bind).await?;
    tracing::info!(%bind, fixtures, "qed-web listening");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
}
