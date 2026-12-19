//! Following a run while it happens: the page and its event stream say the run has finished only
//! once QED has recorded it. Between steps, and between sealing and recording, every step is done
//! while the run is not. Needs `DATABASE_URL`; without it the test prints a note and passes.

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::*;
use http_body_util::BodyExt;
use qed_core::db::runs as dbruns;
use qed_core::run::{StepKind, StepRecord, StepVerdict};
use tower::ServiceExt;
use uuid::Uuid;

/// Reads server-sent events from a response body, one at a time.
struct Events {
    body: Body,
    buf: String,
}

impl Events {
    /// The next event, as its name and its data. `None` when the stream ended.
    async fn next(&mut self) -> Option<(String, serde_json::Value)> {
        loop {
            if let Some(i) = self.buf.find("\n\n") {
                let block: String = self.buf[..i].to_string();
                self.buf.drain(..i + 2);
                let mut name = String::from("message");
                let mut data = String::new();
                for line in block.lines() {
                    if let Some(n) = line.strip_prefix("event:") {
                        name = n.trim().to_string();
                    } else if let Some(d) = line.strip_prefix("data:") {
                        data.push_str(d.trim());
                    }
                }
                if data.is_empty() {
                    continue; // a comment or a keep-alive
                }
                let v = serde_json::from_str(&data).expect("event data is JSON");
                return Some((name, v));
            }
            let frame = tokio::time::timeout(Duration::from_secs(10), self.body.frame())
                .await
                .expect("an event within 10 s")?
                .expect("a frame");
            if let Ok(d) = frame.into_data() {
                self.buf.push_str(&String::from_utf8_lossy(&d));
            }
        }
    }

    /// Events until `want` holds for one, failing if the run is announced as done first.
    async fn until(
        &mut self,
        what: &str,
        want: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        for _ in 0..200 {
            let (name, data) = self.next().await.expect("the stream is still open");
            assert_eq!(
                name, "steps",
                "the run was announced as {name} while it was still running ({what}): {data}"
            );
            if want(&data) {
                return data;
            }
        }
        panic!("no event showed {what}");
    }
}

fn step(idx: u32, name: &str, kind: StepKind) -> StepRecord {
    StepRecord {
        idx,
        name: name.into(),
        kind,
        command: vec!["true".into()],
        image: "local:test".into(),
        sandbox: "none".into(),
        started_at: "2026-12-02T10:00:00Z".into(),
        finished_at: "2026-12-02T10:00:03Z".into(),
        wall_ms: 3000,
        cpu_ms: 2000,
        peak_memory_bytes: 1 << 20,
        exit_code: Some(0),
        signal: None,
        verdict: StepVerdict::Ok,
        counts: true,
        reason: String::new(),
        log: None,
        outputs: BTreeMap::new(),
    }
}

fn step_names(data: &serde_json::Value) -> Vec<String> {
    data["steps"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|s| {
                    format!(
                        "{}:{}",
                        s["name"].as_str().unwrap_or(""),
                        s["status"].as_str().unwrap_or("")
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn a_live_run_is_finished_only_once_recorded() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app_with(&db.pool, |st| st.live_poll = Duration::from_millis(20)).await;
    let pool = &db.pool;
    let env: String = sqlx::query_scalar("select id from environments order by id limit 1")
        .fetch_one(pool)
        .await
        .expect("a seeded environment");
    let run = Uuid::new_v4();
    dbruns::create_run(pool, run, None, None, "project", "qed", &env)
        .await
        .expect("create run");

    // Nothing has started: the page follows the run and says so.
    let page = a.get(&format!("/runs/{run}")).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains(&format!(
        "data-live-run=\"{}/events\"",
        qed_core::address::run_path(run)
    )));
    assert!(page.body.contains("No step has started yet."));

    let resp = a
        .router
        .clone()
        .oneshot(
            Request::get(format!("/runs/{run}/events"))
                .header(header::HOST, "qedsquare.com")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(resp.status(), StatusCode::OK);
    let mut ev = Events {
        body: resp.into_body(),
        buf: String::new(),
    };

    dbruns::step_started(
        pool,
        run,
        0,
        "fetch:source",
        StepKind::Fetch,
        &["git".into()],
    )
    .await
    .expect("step 1 started");
    ev.until("step 1 running", |d| {
        step_names(d) == ["Fetch: source:running"]
    })
    .await;

    // A pause between steps: every step is done, the run is not.
    dbruns::step_finished(pool, run, &step(0, "fetch:source", StepKind::Fetch))
        .await
        .expect("step 1 finished");
    let d = ev
        .until("step 1 passed", |d| {
            step_names(d) == ["Fetch: source:passed"]
        })
        .await;
    assert_eq!(d["passed"], 1);
    assert_eq!(d["total"], 1);
    let page = a.get(&format!("/runs/{run}")).await;
    assert!(
        page.body.contains("data-live-run="),
        "a run between steps is still followed live"
    );
    for _ in 0..5 {
        let (name, _) = ev
            .next()
            .await
            .expect("the stream stays open between steps");
        assert_eq!(name, "steps");
    }

    // A step that starts after the page loaded arrives with its name.
    dbruns::step_started(
        pool,
        run,
        1,
        "build:project",
        StepKind::Build,
        &["lake".into()],
    )
    .await
    .expect("step 2 started");
    ev.until("step 2 appears", |d| {
        step_names(d) == ["Fetch: source:passed", "Build: project:running"]
    })
    .await;
    dbruns::step_finished(pool, run, &step(1, "build:project", StepKind::Build))
        .await
        .expect("step 2 finished");
    dbruns::step_started(pool, run, 2, "seal", StepKind::Seal, &[])
        .await
        .expect("seal started");
    dbruns::step_finished(pool, run, &step(2, "seal", StepKind::Seal))
        .await
        .expect("seal finished");

    // Sealed but not recorded yet: still running.
    ev.until("every step passed", |d| d["passed"] == 3 && d["total"] == 3)
        .await;
    for _ in 0..5 {
        let (name, _) = ev
            .next()
            .await
            .expect("the stream stays open until the run is recorded");
        assert_eq!(name, "steps");
    }

    // Recorded: the stream says so, names the verification, and ends.
    let vid: Uuid = sqlx::query_scalar(
        "select v.id from verifications v where v.visibility = 'public'
           and not exists (select 1 from runs r where r.verification_id = v.id)
         order by v.finished_at desc limit 1",
    )
    .fetch_one(pool)
    .await
    .expect("a public verification");
    sqlx::query(
        "update runs set state = 'finished', result = 'pass', verification_id = $2, finished_at = now() where id = $1",
    )
    .bind(run)
    .bind(vid)
    .execute(pool)
    .await
    .expect("record the run");
    let (name, data) = loop {
        let (name, data) = ev.next().await.expect("a done event");
        if name != "steps" {
            break (name, data);
        }
    };
    assert_eq!(name, "done");
    assert_eq!(data["result"], "pass");
    assert_eq!(data["url"], qed_core::address::run_path(vid));
    assert!(ev.next().await.is_none(), "the stream ends after done");

    // An abandoned run is done too, and points at its own page.
    let lost = Uuid::new_v4();
    dbruns::create_run(pool, lost, None, None, "project", "qed", &env)
        .await
        .expect("create run");
    dbruns::abandon(pool, lost).await.expect("abandon");
    let u = qed_web::pages::run::live_update(pool, lost)
        .await
        .expect("update");
    assert_eq!(u.event, "done");
    assert_eq!(u.data["url"], qed_core::address::run_path(lost));
    assert_eq!(u.data["result"], "fault");

    db.drop().await;
}

#[tokio::test]
async fn live_step_indices_and_logs_stay_fixed_when_a_gap_fills() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = &db.pool;
    let a = app(pool).await;
    let env: String = sqlx::query_scalar("select id from environments order by id limit 1")
        .fetch_one(pool)
        .await
        .expect("a seeded environment");
    let run = Uuid::new_v4();
    dbruns::create_run(pool, run, None, None, "pair", "qed", &env)
        .await
        .expect("create run");

    // The first kernel can start while the export is still waiting for its inputs.
    dbruns::step_started(pool, run, 3, "kernel:module", StepKind::Kernel, &[])
        .await
        .expect("start kernel");
    assert!(
        dbruns::append_log(pool, run, 3, 1, b"Module kernel output\n")
            .await
            .expect("kernel log")
    );
    let update = qed_web::pages::run::live_update(pool, run)
        .await
        .expect("live update");
    assert_eq!(update.data["steps"][0]["index"], 4);
    assert_eq!(update.data["steps"][0]["name"], "Kernel: module");
    let page = a.get(&format!("/runs/{run}")).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("id=\"step-4\""));
    assert!(page.body.contains(&format!(
        "{}/steps/4/log.txt",
        qed_core::address::run_path(run)
    )));
    let log = a.get(&format!("/runs/{run}/steps/4/log.txt")).await;
    assert_eq!(log.status, StatusCode::OK);
    assert!(log.body.contains("Module kernel output"));
    let log = a
        .get(&format!("/api/v1/verifications/{run}/steps/4/log"))
        .await;
    assert_eq!(log.status, StatusCode::OK);
    assert!(log.body.contains("Module kernel output"));

    dbruns::step_started(pool, run, 2, "export:solution", StepKind::Export, &[])
        .await
        .expect("start export");
    assert!(
        dbruns::append_log(pool, run, 2, 1, b"Solution export output\n")
            .await
            .expect("export log")
    );
    dbruns::step_finished(pool, run, &step(3, "kernel:module", StepKind::Kernel))
        .await
        .expect("finish kernel");
    let update = qed_web::pages::run::live_update(pool, run)
        .await
        .expect("live update");
    let steps = update.data["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0]["index"], 3);
    assert_eq!(steps[0]["name"], "Export: solution");
    assert_eq!(steps[0]["status"], "running");
    assert_eq!(steps[1]["index"], 4);
    assert_eq!(steps[1]["name"], "Kernel: module");
    assert_eq!(steps[1]["status"], "passed");

    let page = a.get(&format!("/runs/{run}")).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body.find("id=\"step-3\"").expect("export anchor")
            < page.body.find("id=\"step-4\"").expect("kernel anchor")
    );
    let log = a.get(&format!("/runs/{run}/steps/4/log.txt")).await;
    assert_eq!(log.status, StatusCode::OK);
    assert!(log.body.contains("Module kernel output"));
    let log = a.get(&format!("/runs/{run}/steps/3/log.txt")).await;
    assert_eq!(log.status, StatusCode::OK);
    assert!(log.body.contains("Solution export output"));
    let log = a
        .get(&format!("/api/v1/verifications/{run}/steps/4/log"))
        .await;
    assert_eq!(log.status, StatusCode::OK);
    assert!(log.body.contains("Module kernel output"));
    let missing = a
        .get(&format!("/api/v1/verifications/{run}/steps/2/log"))
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert!(missing.body.contains("available step indices"));

    db.drop().await;
}
