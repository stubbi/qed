mod common;

use axum::http::{StatusCode, header};
use qed_core::db::native;
use serde_json::{Value, json};
use uuid::Uuid;

use common::{TOOLCHAIN, app, fresh_db};

#[tokio::test]
async fn native_uploads_are_private_and_idempotent() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the native API test");
        return Ok(());
    };
    let site = app(&db.pool).await;
    let owner = format!("qed_{}", "a".repeat(64));
    let other = format!("qed_{}", "b".repeat(64));
    let (token_id, _) =
        native::issue_token(&db.pool, "alice", &qed_core::sha256_hex(owner.as_bytes())).await?;
    native::issue_token(&db.pool, "bob", &qed_core::sha256_hex(other.as_bytes())).await?;
    let owner_header = format!("Bearer {owner}");
    let other_header = format!("Bearer {other}");
    let proof = qed_source::Revision::new(
        TOOLCHAIN.into(),
        "theorem proof : True := trivial".into(),
        None,
    )?;
    let body = serde_json::to_string(&proof)?;
    let push = "/api/v1/native/projects/research/drafts";

    let anonymous = site
        .req(
            "POST",
            push,
            &[("content-type", "application/json")],
            Some(&body),
        )
        .await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
    assert!(anonymous.headers.contains_key(header::WWW_AUTHENTICATE));

    let headers = [
        ("authorization", owner_header.as_str()),
        ("content-type", "application/json"),
    ];
    let draft = site.req("POST", push, &headers, Some(&body)).await;
    assert_eq!(draft.status, StatusCode::ACCEPTED, "{}", draft.body);
    assert_eq!(draft.headers[header::CACHE_CONTROL], "private, no-store");
    let status_path = draft.headers[header::LOCATION].to_str()?.to_string();
    let draft: Value = serde_json::from_str(&draft.body)?;
    assert_eq!(draft["state"], "queued");
    assert_eq!(draft["revision"], proof.id());
    let id: Uuid = serde_json::from_value(draft["id"].clone())?;

    let duplicate = site.req("POST", push, &headers, Some(&body)).await;
    assert_eq!(duplicate.status, StatusCode::OK, "{}", duplicate.body);
    let duplicate: Value = serde_json::from_str(&duplicate.body)?;
    assert_eq!(draft["id"], duplicate["id"]);
    let count: i64 =
        sqlx::query_scalar("select count(*) from jobs where payload->>'candidate' = $1")
            .bind(id.to_string())
            .fetch_one(&db.pool)
            .await?;
    assert_eq!(count, 1);

    let status = site.req("GET", &status_path, &headers, None).await;
    assert_eq!(status.status, StatusCode::OK);
    assert_eq!(status.headers[header::CACHE_CONTROL], "private, no-store");
    let stranger = site
        .req(
            "GET",
            &status_path,
            &[("authorization", &other_header)],
            None,
        )
        .await;
    assert_eq!(stranger.status, StatusCode::NOT_FOUND);

    let publish = format!("{status_path}/publish");
    let expected = json!({"verification_id": Uuid::new_v4()}).to_string();
    let early = site.req("POST", &publish, &headers, Some(&expected)).await;
    assert_eq!(early.status, StatusCode::CONFLICT);
    assert_eq!(
        site.get(&format!("/api/v1/native/releases/{id}"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert!(native::revoke_token(&db.pool, token_id).await?);
    assert_eq!(
        site.req("GET", &status_path, &headers, None).await.status,
        StatusCode::UNAUTHORIZED
    );
    db.drop().await;
    Ok(())
}
