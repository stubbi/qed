//! An agent follows a run while it happens, as a person does on the run page: the submission
//! names the run, and REST and MCP read its steps and logs before it is sealed (AGT2-5). Needs
//! `DATABASE_URL`.

mod common;

use std::collections::BTreeMap;

use axum::http::StatusCode;
use common::*;
use qed_core::db::runs as dbruns;
use qed_core::run::{StepKind, StepRecord, StepVerdict};
use serde_json::{Value, json};
use uuid::Uuid;

async fn tool(a: &App, name: &str, args: Value) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": args}});
    let r = a
        .req(
            "POST",
            "/mcp",
            &[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
            ],
            Some(&body.to_string()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body).expect("json");
    v["result"].clone()
}

#[tokio::test]
async fn a_running_run_reads_over_rest_and_mcp() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let pool = &db.pool;
    let submission = "00000000-0000-4000-8000-000000000001";
    let (candidate, env): (Uuid, String) = sqlx::query_as(
        "select s.candidate_id, (select id from environments order by id limit 1)
         from submissions s where s.id = $1::uuid",
    )
    .bind(submission)
    .fetch_one(pool)
    .await
    .expect("the seeded submission");
    let run = Uuid::new_v4();
    dbruns::create_run(pool, run, Some(candidate), None, "project", "qed", &env)
        .await
        .expect("create run");
    sqlx::query("update runs set state = 'running' where id = $1")
        .bind(run)
        .execute(pool)
        .await
        .expect("running");
    dbruns::step_started(
        pool,
        run,
        0,
        "fetch:source",
        StepKind::Fetch,
        &["git".into()],
    )
    .await
    .expect("step 1");
    assert!(
        dbruns::append_log(pool, run, 0, 1, b"Retained fetch output\n")
            .await
            .expect("log")
    );
    dbruns::step_finished(
        pool,
        run,
        &StepRecord {
            idx: 0,
            name: "fetch:source".into(),
            kind: StepKind::Fetch,
            command: vec!["git".into()],
            image: "local:test".into(),
            sandbox: "none".into(),
            started_at: "2026-12-03T10:00:00Z".into(),
            finished_at: "2026-12-03T10:00:03Z".into(),
            wall_ms: 3000,
            cpu_ms: 2000,
            peak_memory_bytes: 1 << 20,
            exit_code: Some(0),
            signal: None,
            verdict: StepVerdict::Ok,
            counts: true,
            reason: String::new(),
            log: None,
            outputs: BTreeMap::from([("log_incomplete".into(), json!(true))]),
        },
    )
    .await
    .expect("step 1 finished");
    let terminal_flag: bool =
        sqlx::query_scalar("select log_truncated from run_steps where run_id = $1 and idx = 0")
            .bind(run)
            .fetch_one(pool)
            .await
            .expect("terminal truncation flag");
    assert!(terminal_flag);
    // Older rows can have an incomplete attestation with an inconsistent live flag.
    sqlx::query(
        "update run_steps set log_truncated = false, log_bytes = 1048576 where run_id = $1 and idx = 0",
    )
    .bind(run)
    .execute(pool)
    .await
    .expect("stale live flag");
    dbruns::step_started(
        pool,
        run,
        1,
        "build:project",
        StepKind::Build,
        &["lake".into()],
    )
    .await
    .expect("step 2");
    assert!(
        dbruns::append_log(pool, run, 1, 1, b"Building Demo.Basic\n")
            .await
            .expect("log")
    );

    // The submission names the run under way.
    let r = a
        .req(
            "GET",
            &format!("/api/v1/submissions/{submission}"),
            &[],
            None,
        )
        .await;
    let v: Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(v["running"]["id"], run.to_string(), "{v}");
    let m = tool(&a, "get_submission", json!({ "id": submission })).await;
    assert_eq!(
        m["structuredContent"]["running"]["id"],
        run.to_string(),
        "{m}"
    );

    // Its steps so far, over REST and MCP.
    let r = a
        .req("GET", &format!("/api/v1/verifications/{run}"), &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body).expect("json");
    let m = tool(&a, "get_verification", json!({ "id": run.to_string() })).await;
    assert_ne!(m["isError"], true, "{m}");
    for v in [&v, &m["structuredContent"]] {
        assert_eq!(v["result"], "running", "{v}");
        assert_eq!(v["sealed"], false, "{v}");
        assert_eq!(v["poll_after_seconds"], 15, "{v}");
        let steps: Vec<(&str, &str)> = v["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| (s["key"].as_str().unwrap(), s["status"].as_str().unwrap()))
            .collect();
        assert_eq!(
            steps,
            [("fetch:source", "passed"), ("build:project", "running")],
            "{v}"
        );
        // AGT3-3: no kernel verdict until the run is sealed, rather than six "not_run".
        assert_eq!(v["kernels"], json!([]), "{v}");
    }
    // UX3-6: the run page shows no kernel strip while the run is under way.
    let page = a.get(&format!("/v/{run}")).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("data-live-run="), "a live page");
    assert!(
        !page.body.contains("class=\"strip"),
        "a strip of kernels not run yet"
    );
    assert!(page.body.contains("QED kept only part of this log."));
    assert!(!page.body.contains("The full log was"));
    let log = a
        .req(
            "GET",
            &format!("/api/v1/verifications/{run}/steps/2/log"),
            &[],
            None,
        )
        .await;
    assert_eq!(log.status, StatusCode::OK, "{}", log.body);
    assert!(log.body.contains("Building Demo.Basic"), "{}", log.body);
    let m = tool(
        &a,
        "get_step_log",
        json!({ "id": run.to_string(), "step": 2 }),
    )
    .await;
    assert!(m.to_string().contains("Building Demo.Basic"), "{m}");

    let retained = a
        .get(&format!("/api/v1/verifications/{run}/steps/1/log"))
        .await;
    assert_eq!(retained.status, StatusCode::OK);
    assert_eq!(retained.body, "Retained fetch output\n");
    assert_eq!(retained.headers["x-qed-log-truncated"], "true");
    let m = tool(
        &a,
        "get_step_log",
        json!({ "id": run.to_string(), "step": 1 }),
    )
    .await;
    assert_eq!(m["structuredContent"]["cut_when_stored"], true, "{m}");

    // Simulate a live prefix retained by a worker from before the storage cap.
    sqlx::query("insert into run_log_chunks (run_id, step_idx, seq, data) values ($1, 1, 2, $2)")
        .bind(run)
        .bind(vec![b'x'; qed_core::blob::LOG_HEAD_CAP + 1])
        .execute(pool)
        .await
        .expect("legacy oversized chunk");
    let capped = a
        .get(&format!("/api/v1/verifications/{run}/steps/2/log"))
        .await;
    assert_eq!(capped.status, StatusCode::OK);
    assert_eq!(capped.body.len(), qed_core::blob::LOG_HEAD_CAP);
    assert!(capped.body.starts_with("Building Demo.Basic\n"));
    assert_eq!(capped.headers["x-qed-log-truncated"], "true");

    // A sealed verification is still sealed, with its files.
    let sealed: Uuid = sqlx::query_scalar(
        "select id from verifications where visibility = 'public' order by finished_at desc limit 1",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let r = a
        .req("GET", &format!("/api/v1/verifications/{sealed}"), &[], None)
        .await;
    let v: Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(v["sealed"], true, "{v}");
    assert!(
        v.get("poll_after_seconds").is_none_or(|p| p.is_null()),
        "{v}"
    );
    db.drop().await;
}
