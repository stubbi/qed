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
        ["First verification", "New commit", "Verification"].contains(&h1)
            || h1.starts_with("Re-check"),
        "{h1}"
    );
    assert!(body.contains("<h2 id=\"h-att\">Attestation</h2>"));
    assert!(body.contains("Verify it yourself"));
    db.drop().await;
}

/// The `<h1>` of a run page.
fn run_h1(body: &str) -> String {
    body.split("<h1 id=\"h-run\">")
        .nth(1)
        .and_then(|s| s.split("</h1>").next())
        .expect("h1")
        .to_string()
}

/// The Runs tab's row of the run linked by `href`.
fn between_runs<'a>(body: &'a str, href: &str) -> &'a str {
    let list = body
        .split("<ol class=\"th-runs\">")
        .nth(1)
        .expect("runs list");
    list.split("<li>")
        .find(|li| li.contains(href))
        .expect("the run's row")
}

/// One run gets one title, on its page and on its theorem's Runs tab. A project's earlier run of
/// another commit, one that declared nothing, makes the run a new commit on both.
#[tokio::test]
async fn a_run_has_one_title_on_its_page_and_on_the_runs_tab() {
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
    // An older commit of the same project, checked once before, and failed.
    sqlx::query(
        "with b as (
            insert into builds select (jsonb_populate_record(null::builds, to_jsonb(b0)
                || jsonb_build_object('id', gen_random_uuid(), 'commit', repeat('e', 40),
                                      'created_at', v0.started_at - interval '2 days'))).*
            from verifications v0 join builds b0 on b0.id = v0.build_id where v0.id = $1
            returning id)
         insert into verifications select (jsonb_populate_record(null::verifications, to_jsonb(v0)
                || jsonb_build_object('id', gen_random_uuid(), 'build_id', (select id from b),
                                      'candidate_id', null, 'result', 'fail', 'reason', null,
                                      'attestation_sha256', repeat('f', 64),
                                      'started_at', v0.started_at - interval '1 day',
                                      'finished_at', v0.started_at - interval '1 day'))).*
         from verifications v0 where v0.id = $1",
    )
    .bind(vid)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "update environments set packages = '{\"mathlib\": \"0123456789abcdef0123\"}'::jsonb
         where id = (select coalesce(v.environment_id, b.environment_id) from verifications v
                     left join builds b on b.id = v.build_id where v.id = $1)",
    )
    .bind(vid)
    .execute(&db.pool)
    .await
    .unwrap();
    let a = app_seeded(&db.pool, |_| {}).await;
    let run = a.get(&qed_core::address::run_path(vid)).await;
    assert_eq!(run.status, StatusCode::OK);
    let title = run_h1(&run.body);
    assert_eq!(title, "New commit");
    let path = theorem_page(&db.pool, "mathlib/Nat.exists_infinite_primes").await;
    let tab = a.get(&format!("{path}?tab=runs")).await;
    let href = format!("href=\"{}\"", qed_core::address::run_path(vid));
    let row = between_runs(&tab.body, &href);
    assert!(row.contains(&format!(">{title}<")), "{row}");
    // The package revisions move to the run page.
    assert!(run.body.contains("<h3>Package revisions</h3>"));
    assert!(run.body.contains("0123456789ab"), "package revision");
    // The Runs crumb leads to the project's runs.
    assert!(
        run.body
            .contains("<a href=\"/leanprover-community/mathlib4/-/runs\">Runs</a>"),
        "{}",
        run.body
            .split("<p class=\"th-crumb\">")
            .nth(1)
            .unwrap_or("")
            .split("</p>")
            .next()
            .unwrap_or("")
    );
    db.drop().await;
}

/// The look-up of a run's earlier runs reads indexes with limits, never a table.
#[tokio::test]
async fn the_run_context_is_read_through_indexes() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let ids: Vec<Uuid> = sqlx::query_scalar("select id from verifications limit 3")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    let mut conn = db.pool.acquire().await.unwrap();
    for setting in ["set enable_seqscan = off", "set enable_sort = off"] {
        sqlx::query(setting).execute(&mut *conn).await.unwrap();
    }
    let plan = qed_core::read::verifications::context_plan(&mut conn, &ids)
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&plan).unwrap();
    let mut seq = Vec::new();
    let mut indexes = Vec::new();
    fn walk(v: &serde_json::Value, seq: &mut Vec<String>, idx: &mut Vec<String>) {
        match v {
            serde_json::Value::Object(m) => {
                let rel = m
                    .get("Relation Name")
                    .and_then(|r| r.as_str())
                    .unwrap_or("?");
                if m.get("Node Type").and_then(|t| t.as_str()) == Some("Seq Scan") {
                    seq.push(rel.to_string());
                }
                if let Some(i) = m.get("Index Name").and_then(|i| i.as_str()) {
                    idx.push(i.to_string());
                }
                m.values().for_each(|x| walk(x, seq, idx));
            }
            serde_json::Value::Array(a) => a.iter().for_each(|x| walk(x, seq, idx)),
            _ => {}
        }
    }
    walk(&v, &mut seq, &mut indexes);
    assert!(seq.is_empty(), "sequential scans of {seq:?}: {plan}");
    for i in [
        "web_verifications_build_recent",
        "verifications_candidate",
        "web_builds_project_recent",
        "web_candidates_project_recent",
    ] {
        assert!(
            indexes.iter().any(|x| x == i),
            "{i} is not used: {indexes:?}"
        );
    }
    assert!(!plan.contains("\"Sort\""), "a sort: {plan}");
    db.drop().await;
}
