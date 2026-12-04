//! Collection publishing uses account authorization and accepts only public revisions.

mod common;

use axum::http::StatusCode;
use common::{app, fresh_db};
use qed_core::db::native;
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test]
async fn collection_writes_are_authenticated_and_atomic() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return Ok(());
    };
    let app = app(&db.pool).await;
    let unauthenticated = app.get("/workspace/collections/new").await;
    assert_eq!(unauthenticated.status, StatusCode::SEE_OTHER);

    let token = format!("qed_{}", "a".repeat(64));
    native::issue_token(
        &db.pool,
        "researcher",
        &qed_core::sha256_hex(token.as_bytes()),
    )
    .await?;
    let authorization = format!("Bearer {token}");
    let path = "/api/v1/native/collections";
    let body = json!({
        "slug": "paper",
        "version": "v1.0",
        "title": "Paper formalization",
        "releases": [Uuid::new_v4()],
    })
    .to_string();
    let missing_token = app
        .req(
            "POST",
            path,
            &[("content-type", "application/json")],
            Some(&body),
        )
        .await;
    assert_eq!(missing_token.status, StatusCode::UNAUTHORIZED);
    let failed = app
        .req(
            "POST",
            path,
            &[
                ("content-type", "application/json"),
                ("authorization", &authorization),
            ],
            Some(&body),
        )
        .await;
    assert_eq!(failed.status, StatusCode::UNPROCESSABLE_ENTITY);
    let response: Value = serde_json::from_str(&failed.body)?;
    assert_eq!(response["error"]["code"], "unavailable_release");
    assert_eq!(
        app.get("/c/researcher/paper/v1.0").await.status,
        StatusCode::NOT_FOUND
    );
    let rows: i64 = sqlx::query_scalar("select count(*) from native_collections")
        .fetch_one(&db.pool)
        .await?;
    assert_eq!(rows, 0);
    db.drop().await;
    Ok(())
}
