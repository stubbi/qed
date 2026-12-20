//! Authenticated exact dependency report downloads through the existing private evidence route.

mod common;

use std::{collections::BTreeMap, sync::Arc};

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use common::*;
use qed_core::{
    attestation::{
        Attestation, DEPENDENCY_BASE_CAPTURE_STEP, RESEARCH_DEPENDENCY_SCHEMA,
        ResearchDependencyEvidence, SCHEMA,
    },
    blob::{BlobStore, LocalBlobStore},
    canonical,
    db::{
        jobs,
        record::{self, RecordIntent},
        registry::{self, CandidateInput},
        runs, verification_batches as batches,
    },
    run::{RunResult, StepKind, StepRecord, StepVerdict},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const ENV: &str = "v4.33.1-0df444a3";
const IMAGE: &str = "test-verify";

async fn client(pool: &PgPool, name: &str, c: char) -> (Uuid, String) {
    let owner: Uuid = sqlx::query_scalar(
        "insert into identities(kind,handle,display_name) values ('agent',$1,$1) returning id",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap();
    let token = format!("qedv_{}", c.to_string().repeat(64));
    batches::issue(
        pool,
        batches::Grant {
            owner,
            environments: &[ENV.into()],
            items_per_hour: Some(10),
            in_flight: Some(10),
            bytes_per_hour: Some(1000000),
            by: "test",
        },
        &qed_core::sha256_hex(token.as_bytes()),
    )
    .await
    .unwrap();
    (owner, token)
}

fn step(
    idx: u32,
    name: &str,
    kind: StepKind,
    command: &[&str],
    verdict: StepVerdict,
    outputs: BTreeMap<String, Value>,
) -> StepRecord {
    StepRecord {
        idx,
        name: name.into(),
        kind,
        command: command.iter().map(|s| (*s).into()).collect(),
        image: IMAGE.into(),
        sandbox: "trusted".into(),
        started_at: "2026-12-08T10:00:00Z".into(),
        finished_at: "2026-12-08T10:00:01Z".into(),
        wall_ms: 1,
        cpu_ms: 1,
        peak_memory_bytes: 1,
        exit_code: Some(if verdict == StepVerdict::Ok { 0 } else { 1 }),
        signal: None,
        verdict,
        counts: true,
        reason: if verdict == StepVerdict::Fault {
            "synthetic incomplete trial".into()
        } else {
            String::new()
        },
        log: None,
        outputs,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Variant {
    Normal,
    CompletedTrial,
    NonCanonical,
    WrongSchema,
    WrongPrefix,
    WrongLength,
    WrongMarker,
    MissingStep,
}

struct Attempt {
    path: String,
    verification: Uuid,
    sha: String,
    bytes: Vec<u8>,
}

/// Synthetic sealed report objects through the actual private batch, run and recording writer.
/// This fixture tests transport and ownership, not verifier coverage.
async fn attempt(
    pool: &PgPool,
    store: &dyn BlobStore,
    owner: Uuid,
    token: &str,
    trial: bool,
    damage: Variant,
) -> Attempt {
    let req = serde_json::from_value(json!({
        "schema":"qed.verification-batch/v1","request_id":Uuid::new_v4(),
        "items":[{"key":"report","environment":ENV,"input":{
            "kind":"pair","challenge":[{"module":"Stmt","path":"Stmt.lean","text":"theorem main : True := trivial"}],
            "solution":{"path":"Proof.lean","text":"import Stmt\ntheorem solution : True := trivial"},
            "comparison":{"kind":"statement","module":"Stmt","target":"main","result":"solution","polarity":"proof"}
        }}]
    })).unwrap();
    let batch = batches::submit(pool, token, &req).await.unwrap().0;
    let item = batches::status(pool, token, batch).await.unwrap().items[0].id;
    let job: Uuid = sqlx::query_scalar(
        "select job_id from verification_batch_items where batch_id=$1 and candidate_id=$2",
    )
    .bind(batch)
    .bind(item)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query("update jobs set state='running',locked_by='report-test',attempts=1,lease_expires_at=now()+interval '5 minutes' where id=$1")
        .bind(job).execute(pool).await.unwrap();
    assert!(
        registry::begin_run(pool, CandidateInput::initial(item), ENV)
            .await
            .unwrap()
            .is_some()
    );
    let run = Uuid::new_v4();
    runs::create_run(pool, run, Some(item), Some(job), "pair", "qed", ENV)
        .await
        .unwrap();
    let prior = step(
        0,
        "fetch:inputs",
        StepKind::Fetch,
        &["qed-verify", "stage"],
        StepVerdict::Ok,
        BTreeMap::new(),
    );
    let preceding = [canonical::sha256_of_serializable(&prior).unwrap()];
    let bundle = json!({"schema":"qed.ordinary-pair-dependency-bundle/v1",
        "pair_input_sha256":"a".repeat(64),"environment_sha256":"b".repeat(64),
        "reference_sha256":"c".repeat(64),"parts":[{"module":"A"},{"module":"B"}]});
    let bundle_sha = canonical::sha256_of(&bundle).unwrap();
    let base_verification = Uuid::new_v4().to_string();
    let base_report_sha = "d".repeat(64);
    let completed = trial && damage == Variant::CompletedTrial;
    let fault = trial && !completed;
    let mut report = if trial {
        json!({"schema":"qed.ordinary-pair-dependency-trial/v1","mode":"incremental","run_id":run,
            "input_sha256":"e".repeat(64),"base_verification":base_verification,
            "bundle_sha256":bundle_sha,"base_check_report_sha256":base_report_sha,
            "base_inclusion":{},"completed":completed,"reason":if fault {"synthetic incomplete trial"} else {""},
            "views":if completed {json!([{},{},{},{}])} else {json!([])},
            "fresh_declarations":if completed {json!([{},{}])} else {json!([])},"preceding_step_sha256":preceding})
    } else {
        json!({"schema":"qed.ordinary-pair-dependency-capture/v1","bundle":bundle,"run_id":run,
            "image":IMAGE,"fresh":[{},{}],"modules":[{},{},{},{}],"axioms":{},"preceding_step_sha256":preceding})
    };
    if damage == Variant::WrongSchema {
        report["schema"] = json!("unknown-report/v1");
    }
    if damage == Variant::WrongPrefix {
        report["preceding_step_sha256"] = json!(["f".repeat(64)]);
    }
    let bytes = if damage == Variant::NonCanonical {
        serde_json::to_vec_pretty(&report).unwrap()
    } else {
        canonical::to_vec(&report).unwrap()
    };
    let sha = store.put(bytes.clone()).await.unwrap();
    let mut outputs = BTreeMap::from([
        ("bundle_sha256".into(), json!(bundle_sha)),
        ("check_report_sha256".into(), json!(sha)),
        (
            "check_report_bytes".into(),
            json!(bytes.len() + usize::from(damage == Variant::WrongLength)),
        ),
    ]);
    let marker = trial.then(|| ResearchDependencyEvidence {
        schema: RESEARCH_DEPENDENCY_SCHEMA.into(),
        bundle_sha256: bundle_sha.clone(),
        check_report_sha256: if damage == Variant::WrongMarker {
            "f".repeat(64)
        } else {
            sha.clone()
        },
    });
    let capture = if damage == Variant::MissingStep {
        step(
            1,
            "analyze",
            StepKind::Analyze,
            &["qed-verify", "analyze"],
            StepVerdict::Ok,
            BTreeMap::new(),
        )
    } else if trial {
        outputs.extend([
            ("base_check_report_sha256".into(), json!(base_report_sha)),
            ("base_verification".into(), json!(base_verification)),
            ("mode".into(), json!("incremental")),
            ("completed".into(), json!(completed)),
        ]);
        step(
            1,
            "capture:dependency-trial",
            StepKind::Analyze,
            &["qed-verify", "capture-dependency-trial"],
            if fault {
                StepVerdict::Fault
            } else {
                StepVerdict::Ok
            },
            outputs,
        )
    } else {
        outputs.insert("parts".into(), bundle["parts"].clone());
        step(
            1,
            DEPENDENCY_BASE_CAPTURE_STEP,
            StepKind::Analyze,
            &["qed-verify", "capture-dependency-base"],
            StepVerdict::Ok,
            outputs,
        )
    };
    let seal = step(
        2,
        "seal",
        StepKind::Seal,
        &["qed-verify", "seal"],
        StepVerdict::Ok,
        BTreeMap::new(),
    );
    let mut a:Attestation=serde_json::from_value(json!({
        "schema": SCHEMA,
        "subject":{"kind":"pair","source":"verification-requests","external_id":item,"inputs":[],
            "target":"main","target_module":"Stmt","candidates":["solution"]},
        "environment":{"id":ENV,"toolchain":"leanprover/lean4:v4.33.1","lean_githash":"test",
            "packages":{},"images":{"verify":IMAGE},"tools":[],"verifier":"test","verifier_sha256":"test","kernel_profile":"test"},
        "steps":[prior,capture,seal],
        "evidence":{"exports":[],"declarations":{"count":0,"sha256":""},"reference_constants":0,"reference_sha256":"c".repeat(64)},
        "claim":{"result":if fault {RunResult::Fault} else {RunResult::Pass},"reason":if fault {"synthetic incomplete trial"} else {""},
            "polarity":"proof","theorem":null,"target":"main","axioms":[],"conditional":false,"kernels":{}},
        "run":{"runner":"qed","operated_by":"qed","run_id":run,"started_at":"2026-12-08T10:00:00Z",
            "finished_at":"2026-12-08T10:00:03Z","host":"test","limits":{}}
    })).unwrap();
    a.research_dependency = marker.clone();
    let a = a.seal().unwrap();
    let intent = if damage == Variant::MissingStep {
        RecordIntent::Ordinary
    } else if trial {
        RecordIntent::PrivateDependencyTrial {
            owner_id: owner,
            job_id: job,
            expected: marker.as_ref(),
        }
    } else {
        RecordIntent::PrivateBaseCapture {
            owner_id: owner,
            job_id: job,
        }
    };
    let mut tx = pool.begin().await.unwrap();
    let recorded = record::record_with_intent(
        &mut tx,
        run,
        Some(CandidateInput::initial(item)),
        None,
        &a,
        &[],
        &[],
        intent,
    )
    .await
    .unwrap();
    if fault {
        assert!(
            jobs::retry_fault(&mut *tx, job, "report-test", "synthetic incomplete trial")
                .await
                .unwrap()
        );
    } else {
        assert!(jobs::complete(&mut *tx, job, "report-test").await.unwrap());
    }
    tx.commit().await.unwrap();
    Attempt {
        path: format!("/api/v1/verification-batches/{batch}/items/{item}/verification"),
        verification: recorded.verification_id,
        sha,
        bytes,
    }
}

#[tokio::test]
async fn private_report_reads_exact_attempt_only_and_checks_the_whole_object() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL not set");
        return;
    };
    let dir = std::env::temp_dir().join(format!("qed-dependency-report-test-{}", Uuid::new_v4()));
    let store = Arc::new(LocalBlobStore::new(&dir));
    let app = app_with(&db.pool, |st| st.blobs = Some(store.clone())).await;
    let (owner, token) = client(&db.pool, "report-owner", 'a').await;
    let (_, other) = client(&db.pool, "report-other", 'b').await;
    let auth = format!("Bearer {token}");
    let other_auth = format!("Bearer {other}");
    let base = attempt(
        &db.pool,
        store.as_ref(),
        owner,
        &token,
        false,
        Variant::Normal,
    )
    .await;
    let trial = attempt(
        &db.pool,
        store.as_ref(),
        owner,
        &token,
        true,
        Variant::Normal,
    )
    .await;
    let completed = attempt(
        &db.pool,
        store.as_ref(),
        owner,
        &token,
        true,
        Variant::CompletedTrial,
    )
    .await;
    let url = |a: &Attempt| {
        format!(
            "{}?verification_id={}&report=dependency",
            a.path, a.verification
        )
    };
    for a in [&base, &trial, &completed] {
        let response = app
            .req(
                "GET",
                &url(a),
                &[("authorization", &auth), ("accept-encoding", "gzip")],
                None,
            )
            .await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        assert_eq!(response.body.as_bytes(), a.bytes);
        assert_eq!(response.headers["content-type"], "application/octet-stream");
        assert_eq!(response.headers["cache-control"], "private, no-store");
        assert_eq!(
            response.headers["content-length"],
            a.bytes.len().to_string()
        );
        assert_eq!(response.headers["x-qed-sha256"], a.sha);
    }
    let default = app
        .req(
            "GET",
            &format!("{}?verification_id={}", base.path, base.verification),
            &[("authorization", &auth)],
            None,
        )
        .await;
    assert_eq!(default.status, StatusCode::OK);
    let wrapper: Value = serde_json::from_str(&default.body).unwrap();
    assert_eq!(wrapper["verification_id"], json!(base.verification));
    assert!(wrapper["attestation"].is_object());
    assert_eq!(
        app.req(
            "GET",
            &format!("{}?report=dependency", base.path),
            &[("authorization", &auth)],
            None
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.req("GET", &url(&base), &[], None).await.status,
        StatusCode::UNAUTHORIZED
    );
    let denied = app
        .req("GET", &url(&base), &[("authorization", &other_auth)], None)
        .await;
    let missing = app
        .req(
            "GET",
            &format!(
                "{}?verification_id={}&report=dependency",
                base.path,
                Uuid::new_v4()
            ),
            &[("authorization", &auth)],
            None,
        )
        .await;
    assert_eq!(denied.status, StatusCode::NOT_FOUND);
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(denied.body, missing.body);
    for (trial, damage) in [
        (false, Variant::NonCanonical),
        (false, Variant::WrongSchema),
        (false, Variant::WrongPrefix),
        (false, Variant::WrongLength),
        (true, Variant::WrongMarker),
        (false, Variant::MissingStep),
    ] {
        let malformed = attempt(&db.pool, store.as_ref(), owner, &token, trial, damage).await;
        let response = app
            .req("GET", &url(&malformed), &[("authorization", &auth)], None)
            .await;
        assert_eq!(response.status, StatusCode::NOT_FOUND);
        assert_eq!(response.body, missing.body);
        assert!(!response.headers.contains_key("x-qed-sha256"));
    }
    assert_eq!(
        app.req(
            "GET",
            &format!(
                "{}?verification_id={}&report=dependency&sha256={}",
                base.path, base.verification, base.sha
            ),
            &[("authorization", &auth)],
            None
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
    // A valid report holds its bounded slot until its response bytes are dropped.
    let pending = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri(url(&base))
                .header("host", "qedsquare.com")
                .header("authorization", &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pending.status(), StatusCode::OK);
    let busy = app
        .req("GET", &url(&trial), &[("authorization", &auth)], None)
        .await;
    assert_eq!(busy.status, StatusCode::TOO_MANY_REQUESTS);
    drop(pending);
    assert_eq!(
        app.req("GET", &url(&trial), &[("authorization", &auth)], None)
            .await
            .status,
        StatusCode::OK
    );
    // Corrupt only the local fixture store. An incomplete or mismatched object
    // never returns a partial successful report or its internal storage path.
    std::fs::write(
        dir.join(qed_core::blob::key_for(&base.sha)),
        b"invalid fixture bytes",
    )
    .unwrap();
    let corrupt = app
        .req("GET", &url(&base), &[("authorization", &auth)], None)
        .await;
    assert_eq!(corrupt.status, StatusCode::NOT_FOUND);
    assert_eq!(corrupt.body, missing.body);
    db.drop().await;
    std::fs::remove_dir_all(&dir).unwrap();
}
