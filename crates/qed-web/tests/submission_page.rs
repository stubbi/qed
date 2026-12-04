//! A submission's page and its API record name the theorems a run checked and did not list, each
//! with the reason, as well as the ones it listed. Needs `DATABASE_URL`; without it the test
//! prints a note and passes.

mod common;

use axum::http::StatusCode;
use common::*;

#[tokio::test]
async fn a_submission_says_what_it_checked_and_did_not_list() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let pool = &db.pool;
    // A candidate whose latest run listed theorems; one of them is made incomplete, as a run that
    // found sorry in it would leave it.
    let (candidate, listed_name, unlisted_name, unlisted_slug): (
        uuid::Uuid,
        String,
        String,
        String,
    ) = sqlx::query_as(
        "select v.candidate_id, min(t.name), max(t.name), max(t.slug) from theorems t
             join verifications v on v.id = t.latest_verification_id
             where v.candidate_id is not null and t.visibility = 'public' and t.status = 'verified'
               and t.name ~ '^[A-Za-z0-9_.]+$'
             group by v.candidate_id having count(*) >= 2 limit 1",
    )
    .fetch_one(pool)
    .await
    .expect("a candidate with two listed theorems");
    sqlx::query("update theorems set status = 'incomplete' where slug = $1")
        .bind(&unlisted_slug)
        .execute(pool)
        .await
        .expect("make one incomplete");
    let id: uuid::Uuid = sqlx::query_scalar(
        "insert into submissions (candidate_id, via) values ($1, 'api') returning id",
    )
    .bind(candidate)
    .fetch_one(pool)
    .await
    .expect("submission");

    let page = a.get(&format!("/submit/{id}")).await;
    assert_eq!(page.status, StatusCode::OK);
    let (listed_part, rest) = page
        .body
        .split_once("Checked, not listed")
        .expect("a section for theorems checked and not listed");
    assert!(
        listed_part.contains(&listed_name),
        "the listed theorem is shown"
    );
    assert!(
        !listed_part.contains(&format!(">{unlisted_name}<")),
        "the unlisted one is not shown as listed"
    );
    let link = format!("href=\"{}\"", qed_web::util::slug_path(&unlisted_slug));
    assert!(rest.contains(&link), "the unlisted theorem links its page");
    assert!(
        rest.contains("incomplete: The proof uses sorry."),
        "the reason is given"
    );

    let api: serde_json::Value =
        serde_json::from_str(&a.get(&format!("/api/v1/submissions/{id}")).await.body)
            .expect("json");
    let not_listed = api["not_listed"].as_array().expect("not_listed");
    assert_eq!(not_listed.len(), 1, "{api}");
    assert_eq!(not_listed[0]["name"], unlisted_name.as_str());
    assert_eq!(not_listed[0]["reason"], "The proof uses sorry.");
    assert!(
        api["listed"]
            .as_array()
            .expect("listed")
            .iter()
            .all(|t| t["reason"].is_null())
    );
    db.drop().await;
}

/// AGT3-2: a fault that QED will try again is not a result. The submission stays unfinished, with
/// no queue position contradicting it, until the last attempt.
#[tokio::test]
async fn a_fault_qed_tries_again_is_not_finished() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let pool = &db.pool;
    let candidate: uuid::Uuid = sqlx::query_scalar(
        "update candidates set state = 'fault'
          where id = (select id from candidates order by created_at limit 1) returning id",
    )
    .fetch_one(pool)
    .await
    .expect("a candidate");
    sqlx::query("delete from jobs where payload->>'candidate' = $1::text")
        .bind(candidate)
        .execute(pool)
        .await
        .expect("no other job");
    let id: uuid::Uuid = sqlx::query_scalar(
        "insert into submissions (candidate_id, via) values ($1, 'api') returning id",
    )
    .bind(candidate)
    .fetch_one(pool)
    .await
    .expect("submission");
    let job: uuid::Uuid = sqlx::query_scalar(
        "insert into jobs (kind, payload, attempts, run_after)
         values ('verify', jsonb_build_object('candidate', $1::text), 1, now() + interval '4 minutes')
         returning id",
    )
    .bind(candidate)
    .fetch_one(pool)
    .await
    .expect("the retry");
    let api = |body: String| -> serde_json::Value { serde_json::from_str(&body).expect("json") };

    let s = api(a.get(&format!("/api/v1/submissions/{id}")).await.body);
    assert_eq!(s["state"], "fault", "{s}");
    assert_eq!(s["finished"], false, "{s}");
    let wait = s["poll_after_seconds"]
        .as_i64()
        .expect("poll_after_seconds");
    assert!(
        (230..=241).contains(&wait),
        "poll when the retry is due: {s}"
    );
    assert!(
        s["queue_position"].as_i64().is_some(),
        "it waits in the queue: {s}"
    );
    let page = a.get(&format!("/submit/{id}")).await.body;
    assert!(page.contains("QED tries the run again"), "the page says so");
    assert!(page.contains("reload it"), "the page is not final");

    sqlx::query("update jobs set state = 'done' where id = $1")
        .bind(job)
        .execute(pool)
        .await
        .expect("the last attempt");
    let s = api(a.get(&format!("/api/v1/submissions/{id}")).await.body);
    assert_eq!(s["finished"], true, "{s}");
    assert!(s["poll_after_seconds"].is_null(), "{s}");
    assert!(s["queue_position"].is_null(), "{s}");
    let page = a.get(&format!("/submit/{id}")).await.body;
    assert!(!page.contains("QED tries the run again"));
    db.drop().await;
}
