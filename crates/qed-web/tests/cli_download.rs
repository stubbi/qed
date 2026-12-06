mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use common::App;
use qed_web::config::Config;
use qed_web::state::AppState;

fn app(production: bool, fixtures: bool) -> App {
    // The page reads counts; a pool that never connects gives up at once.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(100))
        .connect_lazy("postgres://nobody@127.0.0.1:9/none")
        .expect("a lazy pool");
    let mut config = Config::for_tests("unused");
    config.production = production;
    let state = Arc::new(AppState::new(pool, config));
    state.set_fixtures(fixtures);
    App {
        router: qed_web::app(state),
    }
}

#[tokio::test]
async fn cli_download_fixture_uses_the_installer_links_and_stays_out_of_production() {
    let fixture = app(false, true).get("/connect").await;
    assert_eq!(fixture.status, StatusCode::OK);
    assert!(fixture.body.contains("Version 0.0.0-fixture"));
    let assets = "https://github.com/stubbi/qed/releases/download/cli-v0.0.0-fixture";
    for package in [
        "aarch64-apple-darwin.tar.gz",
        "x86_64-apple-darwin.tar.gz",
        "x86_64-unknown-linux-gnu.tar.gz",
        "aarch64-unknown-linux-gnu.tar.gz",
        "x86_64-pc-windows-msvc.zip",
    ] {
        assert!(
            fixture
                .body
                .contains(&format!(r#"href="{assets}/qed-0.0.0-fixture-{package}""#)),
            "download link for {package}"
        );
    }
    assert!(fixture.body.contains(&format!("{assets}/SHA256SUMS")));

    for other in [app(true, true), app(false, false)] {
        let response = other.get("/connect").await;
        assert_eq!(response.status, StatusCode::OK);
        assert!(!response.body.contains("0.0.0-fixture"));
    }
}
