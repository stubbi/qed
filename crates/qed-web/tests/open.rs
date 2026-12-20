//! Open statements: a theorem whose own proof is `sorry` is listed only under Explore's Open
//! filter, labelled, without a kernel strip, never counted as verified and never indexed.
mod common;

use axum::http::StatusCode;
use common::*;

const NAME: &str = "Nat.exists_infinite_primes";

#[tokio::test]
async fn open_statements_have_their_own_filter_and_label() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let changed = sqlx::query(
        "update theorems set status = 'open', first_verified_at = null where name = $1",
    )
    .bind(NAME)
    .execute(&db.pool)
    .await
    .expect("mark open")
    .rows_affected();
    assert_eq!(changed, 1);

    let browse = a.get("/explore").await;
    assert!(browse.body.contains("status=open"), "no Open option");
    assert!(
        !browse.body.contains(&format!(">{NAME}<")),
        "an open statement is listed as verified"
    );

    let open = a.get("/explore?status=open").await;
    check_head("/explore?status=open", &open, false);
    assert!(open.body.contains("open statement"), "no open count");
    assert!(open.body.contains("Open statement"), "no label on the card");
    assert!(
        open.body
            .contains("Nat.<wbr>exists_<wbr>infinite_<wbr>primes")
            || open.body.contains("exists_infinite_primes")
    );
    let card = open.body.split("class=\"xp-card\"").nth(1).unwrap_or("");
    assert!(
        !card.contains("class=\"strip"),
        "an open statement shows a kernel strip"
    );
    assert_eq!(open.body.matches("class=\"xp-card\"").count(), 1);

    let found = a.get("/explore?status=open&q=infinite").await;
    assert_eq!(found.body.matches("class=\"xp-card\"").count(), 1);
    let none = a.get("/explore?status=open&q=zzqqxx").await;
    assert_eq!(none.body.matches("class=\"xp-card\"").count(), 0);

    let page = a
        .get(&format!("/leanprover-community/mathlib4/{NAME}"))
        .await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("An open statement"));
    assert!(
        page.body
            .contains("<meta name=\"robots\" content=\"noindex")
    );

    let api = a
        .req(
            "GET",
            &format!("/api/v1/theorems/mathlib/{NAME}"),
            &[("accept", "application/json")],
            None,
        )
        .await;
    let v: serde_json::Value = serde_json::from_str(&api.body).expect("json");
    assert_eq!(v["status"], "open", "{}", api.body);
    db.drop().await;
}
