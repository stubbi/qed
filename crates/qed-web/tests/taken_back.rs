//! A theorem a failed re-check took back (COR2-05, SEO2-6, AGT2-3): its record shows the failing
//! run's verdicts and date, never the earlier pass's, and says when it last passed. Needs
//! `DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::Value;

#[tokio::test]
async fn a_taken_back_theorem_shows_the_run_that_took_it_back() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    let a = app_seeded(&pool, |_| {}).await;
    // A verified theorem whose own declaration says every kernel accepted it.
    let (slug, project, name, passed): (String, String, String, chrono::DateTime<chrono::Utc>) =
        sqlx::query_as(
            "select t.slug, p.slug, t.name, t.last_verified_at from theorems t
             join projects p on p.id = t.project_id
             where t.status = 'verified' and t.visibility = 'public' and t.name ~ '^[A-Za-z0-9_.]+$'
               and t.last_verified_at is not null and t.latest_declaration_id is not null
             order by t.slug limit 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query(
        "update declarations d set kernels = '{\"kernel:lean-default\": \"accepted\",
             \"kernel:lean-paranoid\": \"accepted\", \"kernel:con-ron\": \"accepted\"}'::jsonb
         from theorems t where t.slug = $1 and d.id = t.latest_declaration_id",
    )
    .bind(&slug)
    .execute(&pool)
    .await
    .unwrap();
    // The re-check, recorded as `record()` takes a listing back: Lean's paranoid kernel
    // rejected, the rest did not run, and the theorem now points at the failed run.
    let failed: uuid::Uuid = sqlx::query_scalar(
        "insert into verifications (candidate_id, build_id, environment_id, verifier_version,
                                    started_at, finished_at, result, reason, kernels, attestation,
                                    attestation_sha256, visibility)
         select v.candidate_id, v.build_id, v.environment_id, v.verifier_version,
                now() + interval '1 day', now() + interval '1 day', 'fail',
                'kernel:lean-paranoid: the kernel rejected it (exit 1)',
                '[{\"name\": \"kernel:lean-default\", \"verdict\": \"ok\", \"counts\": true},
                  {\"name\": \"kernel:lean-paranoid\", \"verdict\": \"rejected\", \"counts\": true},
                  {\"name\": \"kernel:con-ron\", \"verdict\": \"skipped\", \"counts\": true}]'::jsonb,
                '{}', md5(random()::text), 'public'
         from theorems t join verifications v on v.id = t.latest_verification_id
         where t.slug = $1
         returning id",
    )
    .bind(&slug)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "update theorems set status = 'failed', latest_verification_id = $2 where slug = $1",
    )
    .bind(&slug)
    .bind(failed)
    .execute(&pool)
    .await
    .unwrap();

    let r = a
        .get(&format!(
            "/api/v1/theorems/{project}/{}",
            qed_web::util::seg(&name)
        ))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["status"], "failed");
    assert_eq!(v["verification"]["id"], failed.to_string());
    let verdict = |k: &str| {
        v["kernel_verdicts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| {
                x["name"]
                    .as_str()
                    .is_some_and(|n| n.to_lowercase().contains(k))
            })
            .map(|x| x["verdict"].as_str().unwrap_or_default().to_string())
    };
    assert_eq!(
        verdict("paranoid").as_deref(),
        Some("rejected"),
        "{}",
        r.body
    );
    assert_ne!(verdict("ron").as_deref(), Some("accepted"), "{}", r.body);
    assert!(
        v["kernels_accepted"].as_u64() < v["kernels"].as_u64(),
        "{}",
        r.body
    );
    assert_eq!(
        v["last_verified_at"],
        qed_web::util::rfc3339(&passed),
        "the last pass"
    );
    assert_ne!(v["verification"]["finished_at"], v["last_verified_at"]);
    db.drop().await;
}
