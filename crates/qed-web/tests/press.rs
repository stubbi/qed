//! Press assets are discoverable, downloadable and available without client-side code.
mod common;

use axum::http::{StatusCode, header};
use common::*;

#[tokio::test]
async fn press_page_and_assets_are_public() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let press = a.get("/press").await;
    check_head("/press", &press, true);
    assert_eq!(
        attr(&press.body, "<link rel=\"canonical\" href=\""),
        Some("https://qedsquare.com/press")
    );
    assert!(press.body.contains("<h1>Press</h1>"));
    assert!(press.body.contains("https://github.com/stubbi/qed/issues"));
    assert!(!press.body.contains("mailto:"));
    assert!(!press.body.contains("milky-way.js"));
    assert!(press.bytes < 16_384);
    for (file, mime) in [
        ("qed-wordmark-on-light.svg", "image/svg+xml"),
        ("qed-wordmark-on-dark.svg", "image/svg+xml"),
        ("qed-wordmark-on-light.png", "image/png"),
        ("qed-wordmark-on-dark.png", "image/png"),
        ("qed-compact-mark.svg", "image/svg+xml"),
        ("qed-compact-mark.png", "image/png"),
        ("qed-media-kit.zip", "application/zip"),
    ] {
        let path = format!("/static/press/{file}");
        assert!(
            press.body.contains(&format!("href=\"{path}\" download")),
            "no download for {file}"
        );
        let response = a.get(&path).await;
        assert_eq!(response.status, StatusCode::OK, "{path}");
        assert_eq!(response.headers[header::CONTENT_TYPE], mime, "{path}");
        assert!(response.bytes > 100, "{path} is empty");
    }
    for path in ["/about", "/connect"] {
        assert!(a.get(path).await.body.contains("href=\"/press\""), "{path}");
    }
    assert!(
        a.get("/sitemaps/pages.xml")
            .await
            .body
            .contains("<loc>https://qedsquare.com/press</loc>")
    );
    assert!(
        a.get("/llms.txt")
            .await
            .body
            .contains("https://qedsquare.com/press")
    );
    let with_email = app_seeded(&db.pool, |st| {
        st.cfg.press_email = Some("media@example.org".into());
    })
    .await;
    let press = with_email.get("/press").await;
    assert!(press.body.contains("href=\"mailto:media@example.org\""));
    assert!(!press.body.contains("https://github.com/stubbi/qed/issues"));
    db.drop().await;
}
