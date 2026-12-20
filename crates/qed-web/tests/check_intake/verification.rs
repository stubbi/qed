//! A private check's evidence must belong to that check, its account and its environment.

use super::{
    App, body, check, client, code, common, end, export, fits, fresh_db, post, put, sha, site,
    token,
};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use qed_core::attestation::{self, Attestation, Subject};
use qed_core::db::{export_checks as db, jobs, runs::Claim};
use qed_core::export_check::JOB_KIND;
use serde_json::json;
use sqlx::PgPool;
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;

async fn submit(app: &App, auth: &str, namespace: &str) -> Uuid {
    let bytes = export("t");
    let uploaded = put(app, auth, bytes.as_bytes()).await;
    assert!(uploaded.status.is_success(), "{}", uploaded.body);
    let made = post(app, auth, &check(&sha(bytes.as_bytes()), namespace)).await;
    assert_eq!(made.status, StatusCode::ACCEPTED, "{}", made.body);
    body(&made)["id"].as_str().unwrap().parse().unwrap()
}

async fn evidence(app: &App, auth: &str, id: Uuid) -> common::Resp {
    app.req(
        "GET",
        &format!("/api/v1/checks/{id}/verification"),
        &[("authorization", auth)],
        None,
    )
    .await
}

/// Only the verifier output is a fixture. Take the job's actual lease, seal the run against
/// the request the intake stored, and use the worker's transaction to record it and its log entry.
async fn finish(pool: &PgPool, id: Uuid) -> (Uuid, Attestation) {
    let worker = "check-evidence";
    let job = jobs::claim(
        pool,
        worker,
        &[JOB_KIND.into()],
        &["S".into(), "L".into()],
        60,
    )
    .await
    .unwrap()
    .unwrap();
    let claim = Claim {
        job: job.id,
        worker,
        locked_at: job.locked_at,
        lease_secs: 60,
    };
    let db::Begin::Run(check) = db::begin(pool, claim, id).await.unwrap() else {
        panic!("the worker did not claim the submitted check")
    };
    let req = &check.request;
    let image = format!("ghcr.io/stubbi/qed-env@sha256:{}", sha(b"library"));
    let subject = Subject::Export(attestation::ExportSubject {
        module: req.module.clone(),
        submitted: req.export.clone(),
        source: req.source.clone(),
        canonical: attestation::CanonicalExport {
            sha256: sha(b"canonical"),
            bytes: 9,
            form: "qed.canonical-export/v1".into(),
        },
        library_modules: vec!["Init".into(), "Challenge".into()],
        imports: req.imports.clone(),
        library: attestation::ExportLibrary {
            image: image.clone(),
            name_table_sha256: sha(b"name table"),
            basis: attestation::LIBRARY_GIVEN.into(),
        },
        asks: req.subject.clone(),
        target_sha256: None,
        namespace: req.namespace.clone(),
        visibility: req.visibility,
    });
    let run = db::open_run(pool, claim, &check, &subject.digest().unwrap())
        .await
        .unwrap()
        .unwrap();
    let started = "2026-12-19T10:00:00Z";
    let finished = "2026-12-19T10:00:01Z";
    let step = |idx: u32, kind: &str, name: &str| {
        json!({
            "idx": idx, "name": name, "kind": kind, "command": [name], "image": image,
            "sandbox": "pod:gvisor", "started_at": started, "finished_at": finished,
            "wall_ms": 10, "cpu_ms": 8, "peak_memory_bytes": 1000, "exit_code": 0,
            "signal": null, "verdict": "ok", "counts": true, "reason": "", "log": null,
            "outputs": {}
        })
    };
    let kernel = |name: &str| json!({"name": name, "end": "accepted", "cpu_ms": 8, "wall_ms": 10});
    let att: Attestation = serde_json::from_value(json!({
        "schema": attestation::SCHEMA, "subject": subject,
        "environment": {"id": req.environment, "toolchain": common::TOOLCHAIN, "lean_githash": "abc",
            "packages": {}, "images": {"environment": image}, "tools": [], "verifier": "qed-verify test",
            "verifier_sha256": sha(b"verifier"), "kernel_profile": "test"},
        "steps": [step(0, "analyze", "analyze"), step(1, "kernel", "kernel:lean"),
                  step(2, "kernel", "kernel:lean4lean"),
                  {"idx": 3, "name": "advisory:none", "kind": "kernel", "command": [],
                   "image": "", "sandbox": "", "started_at": finished, "finished_at": finished,
                   "wall_ms": 0, "cpu_ms": 0, "peak_memory_bytes": 0, "exit_code": null,
                   "signal": null, "verdict": "fault", "counts": false, "reason": "unavailable",
                   "log": null, "outputs": {}}],
        "evidence": {"exports": [], "declarations": {"count": 1, "sha256": sha(b"t")},
            "reference_constants": 0, "reference_sha256": ""},
        "claim": {"result": "pass", "reason": "", "axioms": [], "conditional": false,
            "kernels": {"kernel:lean": "ok", "kernel:lean4lean": "ok", "advisory:none": "fault"}},
        "run": {"runner": "qed", "operated_by": "qed", "run_id": run, "started_at": started,
            "finished_at": finished, "host": worker, "limits": {}},
        "export_check": {"check": id, "via": req.via, "kernel_time": req.kernel_time,
            "attempts": [{"number": 1, "path": "batch", "why": "no_slot", "cpu_limit_s": 30,
                "kernels": [kernel("kernel:lean"), kernel("kernel:lean4lean")]}],
            "advisory": "none", "counted_result": "at_seal"}
    })).unwrap();
    let att = att.seal().unwrap();
    let end = db::End {
        outcome: db::Outcome::Pass,
        code: None,
        reader_code: None,
        reason: None,
        next_step: None,
        detail: Some(json!({"attestation_sha256": att.attestation_sha256})),
        run_id: Some(run),
        verification_id: None,
    };
    let vid = db::record(pool, claim, id, run, &att, &end)
        .await
        .unwrap()
        .unwrap();
    (vid, att)
}

#[tokio::test]
async fn a_checks_verification_is_private_and_bound_to_its_log_entry() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let app = &site.app;
    let (auth, owner) = client(&db.pool, "c").await;
    let (other, _) = token(&db.pool, "alice", "a").await;
    let id = submit(app, &auth, "batchc/run-1").await;
    assert_eq!(evidence(app, &auth, id).await.status, StatusCode::NOT_FOUND);
    let (vid, att) = finish(&db.pool, id).await;
    let r = evidence(app, &auth, id).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.headers["cache-control"], "private, no-store");
    let (seq, prev): (i64, String) =
        sqlx::query_as("select seq, prev from log_entries where verification_id = $1")
            .bind(vid)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    let entry = qed_core::log::entry_sha256(seq as u64, &prev, &att.attestation_sha256);
    assert_eq!(
        body(&r),
        json!({
            "check_id": id, "verification_id": vid, "attestation": att,
            "attestation_sha256": att.attestation_sha256,
            "log_seq": seq, "entry_sha256": entry, "prev": prev
        })
    );
    fits(app, "get", "/api/v1/checks/{id}/verification", &r).await;
    let mcp = super::mcp_call(app, &auth, "get_check_verification", json!({"id": id})).await;
    assert_eq!(mcp["result"]["structuredContent"], body(&r), "{mcp}");
    let anon = app.get(&format!("/api/v1/checks/{id}/verification")).await;
    assert_eq!(anon.status, StatusCode::UNAUTHORIZED);
    assert_eq!(code(&anon), "authentication_required");
    let unknown = evidence(app, &auth, Uuid::new_v4()).await;
    let theirs = evidence(app, &other, id).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(theirs.status, StatusCode::NOT_FOUND);
    assert_eq!(code(&theirs), code(&unknown));

    // Even an earlier verification of the same input is not this check's own sealed run.
    let repeated = submit(app, &auth, "batchc/run-1").await;
    end(&db.pool, &repeated.to_string(), "reused", Some(vid)).await;
    assert_eq!(
        evidence(app, &auth, repeated).await.status,
        StatusCode::NOT_FOUND
    );
    let refused = submit(app, &auth, "batchc/run-2").await;
    end(&db.pool, &refused.to_string(), "refused", None).await;
    assert_eq!(
        evidence(app, &auth, refused).await.status,
        StatusCode::NOT_FOUND
    );

    // Open the stream while the client still has access. Hold off polling its body until
    // the grant narrows. Even the first event would disclose this ended check's result.
    let request = Request::get(format!("/api/v1/checks/{id}/events"))
        .header("host", "qedsquare.com")
        .header("authorization", auth.as_str())
        .header("accept", "text/event-stream")
        .body(Body::empty())
        .unwrap();
    let stream = app.router.clone().oneshot(request).await.unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    sqlx::query("update verification_clients set environments = array['v4.36.0-ca45ccf8'] where owner_id = $1")
        .bind(owner).execute(&db.pool).await.unwrap();
    let events = tokio::time::timeout(Duration::from_secs(5), stream.into_body().collect())
        .await
        .expect("a stream outside the grant must close")
        .unwrap()
        .to_bytes();
    assert!(
        events.is_empty(),
        "the stream disclosed a check after access ended"
    );

    let headers = [("authorization", auth.as_str())];
    for suffix in ["", "/events"] {
        let path = format!("/api/v1/checks/{id}{suffix}");
        let hidden = app.req("GET", &path, &headers, None).await;
        assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.body);
    }
    let list = app
        .req("GET", "/api/v1/checks?limit=1", &headers, None)
        .await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    assert_eq!(body(&list), json!({"checks": [], "next_cursor": null}));
    let narrowed = evidence(app, &auth, id).await;
    assert_eq!(narrowed.status, StatusCode::NOT_FOUND, "{}", narrowed.body);
    assert!(!narrowed.body.contains(&att.attestation_sha256));
    let mcp = super::mcp_call(app, &auth, "get_check_verification", json!({"id": id})).await;
    assert_eq!(
        mcp["result"]["structuredContent"]["error"]["code"],
        code(&unknown)
    );
    db.drop().await;
}

#[tokio::test]
async fn a_checks_verification_never_returns_corrupt_evidence() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let app = &site.app;
    let (auth, _) = token(&db.pool, "alice", "a").await;
    for (namespace, damage) in [
        (
            "alice/log",
            "update log_entries set prev = repeat('a', 64) where verification_id = $1",
        ),
        (
            "alice/seal",
            "update verifications set attestation = jsonb_set(attestation, '{run,host}', '\"changed\"') where id = $1",
        ),
        // Deserializing into Attestation drops this field, so the typed seal alone still passes.
        (
            "alice/extra",
            "update verifications set attestation = jsonb_set(attestation, '{extra}', 'true') where id = $1",
        ),
        (
            "alice/input",
            "update export_checks set request = jsonb_set(request, '{module}', '\"Another\"') where verification_id = $1",
        ),
    ] {
        let id = submit(app, &auth, namespace).await;
        let (vid, att) = finish(&db.pool, id).await;
        assert_eq!(evidence(app, &auth, id).await.status, StatusCode::OK);
        let changed = sqlx::query(damage)
            .bind(vid)
            .execute(&db.pool)
            .await
            .unwrap();
        assert_eq!(changed.rows_affected(), 1);
        let r = evidence(app, &auth, id).await;
        assert_eq!(
            r.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{namespace}: {}",
            r.body
        );
        assert!(!r.body.contains(&att.attestation_sha256));
        assert!(!r.body.contains(namespace));
    }
    db.drop().await;
}
