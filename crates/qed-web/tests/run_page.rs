//! A run's page: a title from what the run records, a summary, and its steps grouped as Build,
//! Kernels and Evidence in plain words, with digests behind one disclosure (design.md, Run page).

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::json;
use uuid::Uuid;

fn step(idx: u32, name: &str, kind: &str, verdict: &str, counts: bool) -> serde_json::Value {
    json!({"idx": idx, "name": name, "kind": kind, "verdict": verdict, "counts": counts,
        "command": ["qed-verify", kind], "image": format!("ghcr.io/stubbi/qed-{kind}@sha256:{}", "c".repeat(64)),
        "started_at": "2026-12-07T00:00:00Z", "finished_at": "2026-12-07T00:00:01Z", "wall_ms": 1200,
        "exit_code": 0, "reason": "", "log": null, "outputs": {"export_sha256": "d".repeat(64)}})
}

#[tokio::test]
async fn a_run_groups_its_steps_in_plain_words() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let vid: Uuid = sqlx::query_scalar(
        "select latest_verification_id from theorems where slug = 'mathlib/Nat.exists_infinite_primes'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let steps = json!([
        step(0, "fetch:source", "fetch", "ok", true),
        step(1, "build:project", "build", "ok", true),
        step(2, "export:project", "export", "ok", true),
        step(3, "analyze", "analyze", "ok", true),
        step(4, "kernel:lean-default", "kernel", "ok", true),
        step(5, "kernel:nanoda-4.36", "kernel", "ok", false),
        step(6, "capture:registry-package", "capture", "error", true),
        step(7, "seal", "seal", "ok", true),
    ]);
    sqlx::query(
        "update verifications set attestation = jsonb_set(attestation, '{steps}', $2::jsonb), result = 'pass'
         where id = $1",
    )
    .bind(vid)
    .bind(&steps)
    .execute(&db.pool)
    .await
    .unwrap();
    let a = app_seeded(&db.pool, |_| {}).await;
    let page = a.get(&qed_core::address::run_path(vid)).await;
    assert_eq!(page.status, StatusCode::OK);
    let body = &page.body;
    for g in ["Build", "Kernels", "Evidence"] {
        let id = g.to_lowercase();
        assert!(
            body.contains(&format!("<h2 id=\"h-g-{id}\">"))
                && body.contains(&format!(">{g}<span class=\"sr-only\">")),
            "group {g}"
        );
    }
    assert!(body.contains("Fetched the source at "), "fetch");
    assert!(body.contains("Built the project with Lake"));
    assert!(body.contains("Sealed the attestation"));
    assert!(body.contains("<span class=\"rc-tag\">counts</span>"));
    assert!(body.contains("<span class=\"rc-tag\">advisory</span>"));
    assert!(body.contains("Counted kernels decide the verdict. Advisory kernels run for comparison and never change it."));
    assert!(body.contains("No result. It does not affect the verdict."));
    // Digests live behind one disclosure, never in a step's row.
    for summary in body.split("<summary>").skip(1) {
        let summary = summary.split("</summary>").next().unwrap_or("");
        assert!(!summary.contains("sha256:"), "{summary}");
    }
    assert!(body.contains("<summary>Container images and digests</summary>"));
    assert!(body.contains("ghcr.io/stubbi/qed-kernel@sha256:"));
    // The anchors the live script and log links use stay.
    assert!(body.contains("<li id=\"step-1\">") && body.contains("<li id=\"step-8\">"));
    // The summary row and the title.
    for k in [
        "<dt>Started</dt>",
        "<dt>Duration</dt>",
        "<dt>Kernels</dt>",
        "<dt>Result</dt>",
    ] {
        assert!(body.contains(k), "{k}");
    }
    let h1 = body
        .split("<h1 id=\"h-run\">")
        .nth(1)
        .and_then(|s| s.split("</h1>").next())
        .expect("h1");
    assert!(
        h1 == "First verification" || h1.starts_with("Re-check"),
        "{h1}"
    );
    assert!(body.contains("<h2 id=\"h-att\">Attestation</h2>"));
    assert!(body.contains("Verify it yourself"));
    db.drop().await;
}
