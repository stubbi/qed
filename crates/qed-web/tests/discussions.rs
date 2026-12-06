//! Discussions on results and forking a statement into the workspace.
mod common;

use axum::http::{StatusCode, header};
use common::*;

async fn post(a: &App, path: &str, body: &str, cookie: &str) -> Resp {
    a.req(
        "POST",
        path,
        &[
            ("content-type", "application/x-www-form-urlencoded"),
            ("origin", "https://qedsquare.com"),
            ("cookie", cookie),
        ],
        Some(body),
    )
    .await
}

#[tokio::test]
async fn signed_in_accounts_discuss_results_and_fork_statements() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let id: uuid::Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', 'qed:talker', 'T') returning id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let secret = "ef".repeat(32);
    qed_core::db::signin::start_session(
        &db.pool,
        id,
        &qed_core::sha256_hex(b"x"),
        &qed_core::sha256_hex(secret.as_bytes()),
        None,
    )
    .await
    .unwrap();
    let me = format!("__Host-qed-workspace={secret}");
    let slug = "mathlib/Nat.exists_infinite_primes";
    let page = a.get(&format!("/t/{slug}")).await;
    assert!(page.body.contains("Nobody has started a discussion"));
    assert!(
        page.body
            .contains("/workspace?fork=mathlib/Nat.exists_infinite_primes")
    );

    // Without a session, posting asks to sign in.
    let anon = post(&a, "/d", &format!("theorem={slug}&title=Hi&body=Hello"), "").await;
    assert_eq!(anon.headers[header::LOCATION], "/auth");

    let made = post(&a, "/d", &format!("theorem={slug}&title=A+shorter+proof%3F&body=Is+there+one%3F%0A%0ASecond+paragraph+%3Cb%3E"), &me).await;
    assert_eq!(made.status, StatusCode::SEE_OTHER);
    let at = made.headers[header::LOCATION].to_str().unwrap().to_string();
    assert!(at.starts_with("/d/"));
    let thread = a.get(&at).await;
    assert_eq!(thread.status, StatusCode::OK);
    assert!(thread.body.contains("A shorter proof?"));
    assert!(
        thread.body.contains("Second paragraph &#60;b&#62;")
            || thread.body.contains("Second paragraph &lt;b&gt;"),
        "escaped"
    );
    assert!(
        thread
            .body
            .contains("<meta name=\"robots\" content=\"noindex")
    );
    assert!(thread.body.contains("never changes QED's verdict"));

    let replied = post(&a, &at, "body=Yes.", &me).await;
    assert_eq!(replied.status, StatusCode::SEE_OTHER);
    assert!(a.get(&at).await.body.contains("<p>Yes.</p>"));
    let page = a.get(&format!("/t/{slug}")).await;
    assert!(page.body.contains("A shorter proof?"));
    assert!(page.body.contains("2 comments"));

    assert_eq!(a.get("/d/999999").await.status, StatusCode::NOT_FOUND);
    assert_eq!(a.get("/d/abc").await.status, StatusCode::NOT_FOUND);

    // Forking restates the result with sorry in a new draft.
    let fork = a
        .req(
            "GET",
            &format!("/workspace?fork={}", "mathlib%2FNat.exists_infinite_primes"),
            &[("accept", "text/html"), ("cookie", &me)],
            None,
        )
        .await;
    assert_eq!(fork.status, StatusCode::OK);
    assert!(
        fork.body.contains("exists_infinite_primes_proof"),
        "{}",
        &fork.body[..fork.body.len().min(400)]
    );
    assert!(fork.body.contains("sorry"));
    assert!(fork.body.contains("value=\"exists-infinite-primes-proof\""));
    db.drop().await;
}
