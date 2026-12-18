//! Following owners and accounts, and Home.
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

async fn get(a: &App, path: &str, cookie: &str) -> Resp {
    a.req(
        "GET",
        path,
        &[("accept", "text/html"), ("cookie", cookie)],
        None,
    )
    .await
}

#[tokio::test]
async fn following_fills_home_and_the_mark_leads_there() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let id: uuid::Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', 'qed:reader', 'Reader') returning id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let secret = "ab".repeat(32);
    qed_core::db::signin::start_session(
        &db.pool,
        id,
        &qed_core::sha256_hex(b"token"),
        &qed_core::sha256_hex(secret.as_bytes()),
        None,
    )
    .await
    .unwrap();
    let me = format!("__Host-qed-workspace={secret}");

    assert_eq!(
        get(&a, "/home", "").await.headers[header::LOCATION],
        "/auth"
    );
    let home = get(&a, "/home", &me).await;
    assert_eq!(home.status, StatusCode::OK);
    assert_eq!(home.headers[header::CACHE_CONTROL], "private, no-store");
    assert!(home.body.contains("You follow nobody yet"));
    assert!(
        home.body.contains("href=\"/leanprover-community\""),
        "owners are suggested"
    );

    // The mark leads Home when signed in, and to the registry otherwise.
    assert_eq!(get(&a, "/", &me).await.headers[header::LOCATION], "/home");
    assert_eq!(get(&a, "/", "").await.status, StatusCode::OK);

    // An account cannot follow itself, by its handle or by an owner it claimed.
    sqlx::query(
        "insert into owner_claims (login, identity_id, github_id) values ('readers-org', $1, '77')",
    )
    .bind(id)
    .execute(&db.pool)
    .await
    .unwrap();
    for me_too in ["reader", "Readers-Org"] {
        post(&a, "/follows", &format!("handle={me_too}&follow=1"), &me).await;
    }
    let mine: i64 = sqlx::query_scalar("select count(*) from follows where follower_id = $1")
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(mine, 0);

    let followed = post(
        &a,
        "/follows",
        "handle=leanprover-community&follow=1&back=%2Fhome",
        &me,
    )
    .await;
    assert_eq!(followed.status, StatusCode::SEE_OTHER);
    assert_eq!(followed.headers[header::LOCATION], "/home");
    let home = get(&a, "/home", &me).await;
    assert!(
        home.body.contains("class=\"fd-head\""),
        "a group for Mathlib"
    );
    assert!(home.body.contains("new results"));
    assert!(home.body.contains("class=\"xp-card\""));
    assert!(home.body.contains("All from @leanprover-community"));

    let who = get(&a, "/auth/me", &me).await;
    assert!(
        who.body.contains("\"follows\":[\"leanprover-community\"]"),
        "{}",
        who.body
    );
    let page = get(&a, "/leanprover-community", "").await;
    assert!(page.body.contains("1 follower"));
    assert!(page.body.contains("data-follow=\"leanprover-community\""));

    // A return address on another host is never followed.
    let away = post(
        &a,
        "/follows",
        "handle=leanprover-community&follow=0&back=%2F%2Fevil.example",
        &me,
    )
    .await;
    assert_eq!(away.headers[header::LOCATION], "/leanprover-community");
    // Form decoding must not turn a return path into a browser-normalized host.
    for back in [
        "%2F%09%2Fevil.example",
        "%2F%0D%2Fevil.example",
        "%2F%0A%2Fevil.example",
        "%2F%5Cevil.example",
        "%2Fhome%00",
        "%2Fhome%20next",
    ] {
        let response = post(
            &a,
            "/follows",
            &format!("handle=leanprover-community&follow=0&back={back}"),
            &me,
        )
        .await;
        assert_eq!(response.status, StatusCode::SEE_OTHER, "{back}");
        assert_eq!(response.headers[header::LOCATION], "/leanprover-community");
    }
    let local = post(
        &a,
        "/follows",
        "handle=leanprover-community&follow=0&back=%2Fexplore%3Fq%3DLean%2520proof%23results",
        &me,
    )
    .await;
    assert_eq!(
        local.headers[header::LOCATION],
        "/explore?q=Lean%20proof#results"
    );
    assert!(
        get(&a, "/home", &me)
            .await
            .body
            .contains("You follow nobody yet")
    );

    // Without a session, following asks to sign in.
    assert_eq!(
        post(&a, "/follows", "handle=x&follow=1", "").await.headers[header::LOCATION],
        "/auth"
    );
    db.drop().await;
}

async fn account(db: &Db, handle: &str) -> uuid::Uuid {
    sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, $2) returning id",
    )
    .bind(format!("qed:{handle}"))
    .bind(handle)
    .fetch_one(&db.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_follow_follows_the_person() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let _a = app(&db.pool).await;
    let reader = account(&db, "reader").await;
    let alice = account(&db, "alice").await;
    assert!(
        qed_core::db::follows::follow(&db.pool, reader, "alice")
            .await
            .unwrap()
    );
    assert_eq!(
        qed_core::db::follows::followers(&db.pool, "alice")
            .await
            .unwrap(),
        1
    );

    // Alice changes her handle, and someone else takes the old one.
    sqlx::query("update identities set handle = 'qed:alice2' where id = $1")
        .bind(alice)
        .execute(&db.pool)
        .await
        .unwrap();
    let newcomer = account(&db, "alice").await;

    assert_eq!(
        qed_core::db::follows::following(&db.pool, reader)
            .await
            .unwrap(),
        vec!["alice2".to_string()]
    );
    assert_eq!(
        qed_core::db::follows::followers(&db.pool, "alice")
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        qed_core::db::follows::followers_of(&db.pool, Some(newcomer), "alice")
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        qed_core::db::follows::followers_of(&db.pool, Some(alice), "alice2")
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        qed_core::db::follows::following_count(&db.pool, reader)
            .await
            .unwrap(),
        1
    );

    // A follow of an owner nobody has claimed lands on the account that claims it later.
    qed_core::db::follows::follow(&db.pool, reader, "some-org")
        .await
        .unwrap();
    qed_core::db::signin::claim(&db.pool, alice, "some-org", "99")
        .await
        .unwrap();
    assert_eq!(
        qed_core::db::follows::followers_of(&db.pool, Some(alice), "alice2")
            .await
            .unwrap(),
        1,
        "one follower, counted once"
    );
    let stored: Option<uuid::Uuid> =
        sqlx::query_scalar("select identity_id from follows where handle = 'some-org'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(stored, Some(alice));
    db.drop().await;
}
