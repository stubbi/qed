//! A witness can follow the flow from the site: a run's page offers the files a witness needs,
//! the witness page and the API's `unknown_witness` error say how to get a key registered. Needs
//! `DATABASE_URL`; without it the test prints a note and passes.

mod common;

use std::collections::BTreeMap;

use axum::http::StatusCode;
use common::*;
use qed_core::attestation::{
    Attestation, Claim, DeclarationsDigest, EnvironmentRecord, Evidence, PairSubject, RunInfo,
    SCHEMA, Subject,
};
use qed_core::run::RunResult;
use serde_json::{Value, json};

fn attestation() -> Attestation {
    Attestation {
        schema: SCHEMA.into(),
        subject: Subject::Pair(PairSubject {
            source: "witness-test".into(),
            external_id: "x-1".into(),
            origin: None,
            inputs: vec![],
            target: "T.main".into(),
            target_module: "T".into(),
            candidates: vec!["T.solution".into()],
        }),
        environment: EnvironmentRecord {
            id: "v4.36.0-00000000".into(),
            toolchain: "leanprover/lean4:v4.36.0".into(),
            lean_githash: "611c117".into(),
            packages: BTreeMap::new(),
            images: BTreeMap::new(),
            tools: vec![],
            verifier: "qed-verify 0.1.0".into(),
            verifier_sha256: "00".into(),
            kernel_profile: "v4.36-six".into(),
        },
        steps: vec![],
        evidence: Evidence {
            exports: vec![],
            declarations: DeclarationsDigest {
                count: 0,
                sha256: String::new(),
            },
            reference_constants: 0,
            reference_sha256: String::new(),
        },
        claim: Claim {
            result: RunResult::Pass,
            reason: String::new(),
            polarity: None,
            theorem: None,
            target: None,
            axioms: vec![],
            conditional: false,
            kernels: BTreeMap::new(),
            comparisons: vec![],
        },
        run: RunInfo {
            runner: "ed25519:0000000000000000".into(),
            operated_by: "witness".into(),
            run_id: "r".into(),
            started_at: "2026-12-02T10:00:00Z".into(),
            finished_at: "2026-12-02T10:00:02Z".into(),
            host: "local".into(),
            limits: BTreeMap::new(),
        },
        attestation_sha256: String::new(),
    }
}

#[tokio::test]
async fn a_witness_finds_its_files_and_how_to_register() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let pool = &db.pool;
    let register = "https://github.com/stubbi/qed/issues/new?template=witness-key.yml";

    // A sealed run whose candidate holds the spec the worker read, and whose attestation records
    // its environment, as the engine writes them.
    let (vid, candidate): (uuid::Uuid, uuid::Uuid) = sqlx::query_as(
        "select v.id, v.candidate_id from verifications v
         where v.visibility = 'public' and v.candidate_id is not null limit 1",
    )
    .fetch_one(pool)
    .await
    .expect("a run with a candidate");
    let spec = json!({"kind": "project", "source": "submissions", "external_id": "x",
                      "repo": "https://github.com/example/proofs", "commit": "0123456789abcdef0123456789abcdef01234567"});
    sqlx::query("update candidates set payload = payload || jsonb_build_object('spec', $2::jsonb) where id = $1")
        .bind(candidate)
        .bind(&spec)
        .execute(pool)
        .await
        .expect("spec");
    sqlx::query("update verifications set attestation = attestation || jsonb_build_object('environment', $2::jsonb) where id = $1")
        .bind(vid)
        .bind(serde_json::to_value(attestation().environment).expect("environment"))
        .execute(pool)
        .await
        .expect("environment");

    let page = a.get(&format!("/v/{vid}")).await;
    assert_eq!(page.status, StatusCode::OK);
    for name in ["spec.json", "environment.json"] {
        let link = format!("href=\"/api/v1/verifications/{vid}/files/{name}\" download");
        assert!(page.body.contains(&link), "the run page offers {name}");
        let r = a
            .get(&format!("/api/v1/verifications/{vid}/files/{name}"))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{name}");
        assert_eq!(
            r.headers.get("content-type").and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
        let v: Value = serde_json::from_str(&r.body).expect("JSON");
        if name == "spec.json" {
            assert_eq!(v, spec, "spec.json is the spec the worker read");
        } else {
            assert_eq!(v["toolchain"], "leanprover/lean4:v4.36.0");
            assert!(v.get("kernels").is_some(), "{v}");
        }
    }
    let r = a
        .get(&format!("/api/v1/verifications/{vid}/files/nope.json"))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(
        r.body
            .contains("Its files are: spec.json, environment.json"),
        "{}",
        r.body
    );

    // The witness page names the form and does not contradict itself.
    let w = a.get("/witness").await;
    assert!(
        w.body
            .contains(&format!("href=\"{}\"", register.replace('&', "&amp;"))),
        "the form"
    );
    assert!(!w.body.contains("Anyone can be one"));
    assert!(!w.body.contains("QED does not choose or approve witnesses"));
    assert!(
        w.body
            .contains("for now QED&#39;s operators register the keys")
            || w.body.contains("for now QED's operators register the keys")
    );
    let md = a.get("/witness.md").await;
    assert!(md.body.contains(register), "{}", md.body);

    // A run signed by a key QED does not know is refused, with the way to register it.
    let key = qed_core::witness::generate_key();
    let kid = qed_core::log::key_id(&key.verifying_key());
    let sub = qed_core::witness::SignedWitnessRun {
        payload: qed_core::witness::WitnessRun {
            schema: qed_core::witness::SCHEMA.into(),
            witness: kid,
            subject_sha256: "00".repeat(32),
            attestation: attestation(),
            declarations: vec![],
            submitted_at: "2026-12-02T10:00:03Z".into(),
        },
        signature: String::new(),
    };
    let body = serde_json::to_string(&sub).expect("json");
    let r = a
        .req(
            "POST",
            "/api/v1/witness-runs",
            &[("content-type", "application/json")],
            Some(&body),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    let e: Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(e["error"]["code"], "unknown_witness");
    let next = e["error"]["next"].as_str().unwrap_or("");
    assert!(next.contains(register), "{next}");
    assert!(
        next.contains("key_id") && next.contains("public_key"),
        "{next}"
    );
    db.drop().await;
}
