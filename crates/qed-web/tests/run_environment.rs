//! A run's `environment.json` describes the environment the run used, as its attestation records
//! it, even after the environment registered under the same id changed (UX2-5). Needs
//! `DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

#[tokio::test]
async fn environment_json_is_the_attested_environment() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    let (vid, env): (uuid::Uuid, String) = sqlx::query_as(
        "select v.id, coalesce(v.environment_id, b.environment_id) from verifications v
         left join builds b on b.id = v.build_id
         where v.visibility = 'public' and coalesce(v.environment_id, b.environment_id) is not null
         order by v.finished_at desc limit 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let attested = "/opt/lean/bin/leanchecker-paranoid";
    sqlx::query(
        "update verifications set attestation = attestation
            || jsonb_build_object('environment', $2::jsonb, 'steps', $3::jsonb) where id = $1",
    )
    .bind(vid)
    .bind(json!({"id": env, "toolchain": "leanprover/lean4:v4.36.0", "lean_githash": "abc",
        "packages": {}, "images": {"verify": "ghcr.io/stubbi/qed-verify@sha256:1"}, "tools": [],
        "verifier": "qed-verify 0.1.0", "verifier_sha256": "0", "kernel_profile": "v4.36"}))
    .bind(json!([
        {"idx": 4, "name": "kernel:lean-paranoid", "kind": "kernel",
         "command": [attested, "--silent", "--from-export", "/work/export.ndjson"],
         "image": "local:cd6d", "counts": true,
         "outputs": {"version": "4.36.0", "from": "leanprover/lean4:v4.36.0", "binary_sha256": "cd9a6ddb", "input": "export", "family": "lean"}},
        {"idx": 5, "name": "kernel:nanoda-4.36", "kind": "kernel", "command": ["/opt/nanoda"],
         "image": "local:aa", "counts": false, "outputs": {"version": "0.3", "binary_sha256": "aa11"}},
        {"idx": 6, "name": "compare:comparator", "kind": "compare", "command": ["lake", "comparator"],
         "image": "local:bb", "counts": true, "outputs": {"version": "4.36.0"}}
    ]))
    .execute(&pool)
    .await
    .unwrap();
    // The environment registered under the same id changes after the run, as a worker that starts
    // with an upgraded kernel registers it.
    sqlx::query(
        "update environments set kernels = $2 where id = $1",
    )
    .bind(&env)
    .bind(json!([{"name": "lean-paranoid", "argv": ["/bin/sh", "-c", "exit 1", "{export}"], "counts": true}]))
    .execute(&pool)
    .await
    .unwrap();
    let a = app_seeded(&pool, |_| {}).await;
    let r = a
        .req(
            "GET",
            &format!("/api/v1/verifications/{vid}/files/environment.json"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(
        !r.body.contains("/bin/sh"),
        "the current row is not the run's: {}",
        r.body
    );
    let v: Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(v["id"], env.as_str());
    assert_eq!(v["kernel_profile"], "v4.36");
    let kernels = v["kernels"].as_array().expect("kernels");
    assert_eq!(kernels.len(), 2, "{v}");
    assert_eq!(kernels[0]["name"], "lean-paranoid");
    assert_eq!(kernels[0]["command"][0], attested);
    assert_eq!(kernels[0]["binary_sha256"], "cd9a6ddb");
    assert_eq!(kernels[0]["version"], "4.36.0");
    assert_eq!(
        kernels[1]["counts"], false,
        "advisory kernels keep their flag"
    );
    assert_eq!(v["comparators"][0]["name"], "comparator", "{v}");
    db.drop().await;
}
