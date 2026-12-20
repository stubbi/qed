//! Publishing verified batch items over HTTP (ADR 0045): the codes and next steps a client gets,
//! the answers the OpenAPI document describes, and the theorem a published item becomes, with its
//! source, licence, notice and reported credit. The worker's side runs through qed-core's
//! functions, as `qed-worker` calls them.

mod common;

use std::collections::BTreeMap;

use axum::http::StatusCode;
use common::*;
use qed_core::attestation::Attestation;
use qed_core::db::batch_publications as publications;
use qed_core::db::registry::CandidateInput;
use qed_core::db::{record, runs, verification_batches as batches};
use qed_web::schema_check::{Mode, check};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

const ENV: &str = "v4.36.0-test";
const STATEMENT: &str = "theorem main : True := sorry";
const PROOF: &str = "import Stmt\ntheorem solution : True := True.intro";
const REPO: &str = "https://github.com/publication-test/proofs";

async fn client(pool: &PgPool, name: &str, c: char) -> String {
    let owner: Uuid = sqlx::query_scalar(
        "insert into identities(kind,handle,display_name) values ('agent',$1,$2) returning id",
    )
    .bind(format!("qed:{name}"))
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
            bytes_per_hour: Some(1_000_000),
            by: "test",
        },
        &qed_core::sha256_hex(token.as_bytes()),
    )
    .await
    .unwrap();
    token
}

fn kernel(idx: u32, name: &str, family: &str, own: bool, verdict: &str) -> Value {
    json!({"idx": idx, "name": name, "kind": "kernel", "command": [name], "image": "test",
        "sandbox": "test", "started_at": "2026-12-13T10:00:00Z", "finished_at": "2026-12-13T10:00:01Z",
        "wall_ms": 1, "cpu_ms": 1, "peak_memory_bytes": 1, "exit_code": 0, "signal": null,
        "verdict": verdict, "counts": true, "reason": "", "log": null,
        "outputs": {"family": family, "own": own, "input": "export"}})
}

/// The declaration a pair's run lists, as a witness reports it.
fn declarations() -> Vec<qed_core::witness::DeclarationHashes> {
    vec![qed_core::witness::DeclarationHashes {
        name: "QedSubmission.solution".into(),
        kind: "theorem".into(),
        type_sha256: "a".repeat(64),
        statement_sha256: "b".repeat(64),
        axioms: vec![],
    }]
}

fn attestation(run: Uuid, key: &str, source: &str, result: &str) -> Attestation {
    let input = |role: &str, module: &str, path: String, text: &str| {
        json!({"role": role, "module": module, "path": path,
               "sha256": qed_core::sha256_hex(text.as_bytes()), "bytes": text.len()})
    };
    let second = if result == "pass" { "ok" } else { "rejected" };
    let a: Attestation = serde_json::from_value(json!({
        "schema": qed_core::attestation::SCHEMA,
        "subject": {"kind": "pair", "source": source, "external_id": key, "origin": null,
            "inputs": [input("challenge", "Stmt", format!("statements/{key}.lean"), STATEMENT),
                       input("solution", "QedSubmission", format!("proofs/{key}.lean"), PROOF)],
            "target": "main", "target_module": "Stmt", "candidates": ["solution"]},
        "environment": {"id": ENV, "toolchain": "leanprover/lean4:v4.36.0", "lean_githash": "test",
            "packages": {}, "images": {}, "tools": [], "verifier": "test", "verifier_sha256": "test",
            "kernel_profile": "test"},
        "steps": [kernel(0, "kernel:lean", "lean", true, "ok"), kernel(1, "kernel:nanoda", "nanoda", false, second)],
        "evidence": {"exports": [], "declarations": {"count": 1, "sha256": qed_core::witness::declarations_sha256(&declarations()).unwrap()}, "reference_constants": 0, "reference_sha256": ""},
        "claim": {"result": result, "reason": "", "polarity": "proof", "theorem": null, "target": "main",
            "axioms": [], "conditional": false, "kernels": {}},
        "run": {"runner": "qed", "operated_by": "qed", "run_id": run, "started_at": "2026-12-13T10:00:00Z",
            "finished_at": "2026-12-13T10:00:02Z", "host": "test", "limits": {}}
    }))
    .unwrap();
    a.seal().unwrap()
}

async fn finish(
    pool: &PgPool,
    candidate: Uuid,
    job: Uuid,
    project: Option<Uuid>,
    att: impl Fn(Uuid) -> Attestation,
) -> Uuid {
    let run = Uuid::new_v4();
    runs::create_run(pool, run, Some(candidate), Some(job), "pair", "qed", ENV)
        .await
        .unwrap();
    let declaration = record::DeclarationRow {
        name: "QedSubmission.solution".into(),
        kind: "theorem".into(),
        module: Some("QedSubmission".into()),
        line: Some(2),
        type_text: "True".into(),
        type_sha256: "a".repeat(64),
        statement_sha256: "b".repeat(64),
        value_sha256: None,
        axioms: vec![],
        docstring: None,
        uses: vec![],
        sorry_in_statement: false,
        sorry_in_proof: false,
        closure_sha256: None,
    };
    let mut tx = pool.begin().await.unwrap();
    let recorded = record::record(
        &mut tx,
        run,
        Some(CandidateInput::initial(candidate)),
        project,
        &att(run),
        &[declaration],
        &[],
    )
    .await
    .unwrap();
    sqlx::query("update jobs set state = 'done', attempts = 1, updated_at = now() where id = $1")
        .bind(job)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    recorded.verification_id
}

fn violations(
    doc: &Value,
    path: &str,
    method: &str,
    status: StatusCode,
    body: &str,
) -> Vec<String> {
    let schema = &doc["paths"][path][method]["responses"][status.as_str()]["content"]["application/json"]
        ["schema"];
    assert!(schema.is_object(), "{method} {path} documents no {status}");
    let value: Value = serde_json::from_str(body).unwrap();
    check(&value, schema, doc, Mode::Strict)
        .into_iter()
        .map(|v| v.message)
        .collect()
}

#[tokio::test]
async fn a_client_publishes_a_pass_and_qed_lists_it_with_its_source_and_credit() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let pool = &db.pool;
    sqlx::query("insert into environments (id, toolchain) values ($1, 'leanprover/lean4:v4.36.0')")
        .bind(ENV)
        .execute(pool)
        .await
        .unwrap();
    let token = client(pool, "Proof observer", 'c').await;
    let other = client(pool, "Another observer", 'd').await;
    let items: Vec<Value> = ["good", "bad"].iter().map(|k| json!({
        "key": k, "environment": ENV,
        "input": {"kind": "pair",
            "challenge": [{"module": "Stmt", "path": format!("statements/{k}.lean"), "text": STATEMENT}],
            "solution": {"path": format!("proofs/{k}.lean"), "text": PROOF},
            "comparison": {"kind": "statement", "module": "Stmt", "target": "main", "result": "solution", "polarity": "proof"}},
        "contributors": [{"provider": "github", "handle": "Alice-Proves"}]
    })).collect();
    let request: qed_source::verification::Batch = serde_json::from_value(json!({
        "schema": "qed.verification-batch/v1", "request_id": Uuid::new_v4(), "items": items
    }))
    .unwrap();
    let (batch, _) = batches::submit(pool, &token, &request).await.unwrap();
    let status = batches::status(pool, &token, batch).await.unwrap();
    let id = |key: &str| status.items.iter().find(|i| i.key == key).unwrap().id;
    let job = |candidate: Uuid| async move {
        sqlx::query_scalar::<_, Uuid>(
            "select job_id from verification_batch_items where candidate_id = $1",
        )
        .bind(candidate)
        .fetch_one(pool)
        .await
        .unwrap()
    };
    finish(pool, id("good"), job(id("good")).await, None, |r| {
        attestation(r, "good", "verification-requests", "pass")
    })
    .await;
    finish(pool, id("bad"), job(id("bad")).await, None, |r| {
        attestation(r, "bad", "verification-requests", "fail")
    })
    .await;

    let doc: Value = serde_json::from_str(&a.get("/api/openapi.json").await.body).unwrap();
    let url = format!("/api/v1/verification-batches/{batch}/publish");
    let body = |items: &str| {
        format!(
            r#"{{"source":{{"repository":"{REPO}","commit":"{}"}}{items}}}"#,
            "c".repeat(40)
        )
    };
    let post = |uri: String, t: Option<String>, b: String| {
        let a = &a;
        async move {
            let auth = t.map(|t| format!("Bearer {t}"));
            let mut headers = vec![("content-type", "application/json")];
            if let Some(h) = &auth {
                headers.push(("authorization", h.as_str()));
            }
            a.req("POST", &uri, &headers, Some(&b)).await
        }
    };
    let error = |r: &Resp| -> (String, String) {
        let v: Value = serde_json::from_str(&r.body).unwrap();
        (
            v["error"]["code"].as_str().unwrap_or_default().to_string(),
            v["error"]["next"].as_str().unwrap_or_default().to_string(),
        )
    };

    let r = post(url.clone(), None, body("")).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = post(url.clone(), Some(other.clone()), body("")).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    let r = post(
        url.clone(),
        Some(token.clone()),
        body("").replace(REPO, "https://github.com/publication-test/proofs.git"),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert!(r.body.contains("without .git"), "{}", r.body);
    let r = post(
        url.clone(),
        Some(token.clone()),
        body(r#","items":["bad"]"#),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    let (code, next) = error(&r);
    assert_eq!(code, "publication_not_eligible");
    assert!(
        r.body
            .contains("item bad cannot be published: it failed its verification")
            && !next.is_empty()
    );

    let r = post(url.clone(), Some(token.clone()), body("")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(
        violations(
            &doc,
            "/api/v1/verification-batches/{id}/publish",
            "post",
            r.status,
            &r.body
        ),
        Vec::<String>::new()
    );
    let v: Value = serde_json::from_str(&r.body).unwrap();
    let shown: BTreeMap<&str, &Value> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["key"].as_str().unwrap(), &i["publication"]))
        .collect();
    assert_eq!(shown["good"]["state"], "checking_source");
    assert!(shown["bad"].is_null());
    let r = post(url.clone(), Some(token.clone()), body("")).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "a repeat records nothing: {}",
        r.body
    );
    let elsewhere = format!(
        r#"{{"source":{{"repository":"{REPO}","commit":"{}"}},"items":["good"]}}"#,
        "d".repeat(40)
    );
    let r = post(url.clone(), Some(token.clone()), elsewhere).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(error(&r).0, "publication_source_conflict");

    // The worker confirms the source and publishes the private pass.
    let (source_id, publish_job): (Uuid, Uuid) = sqlx::query_as(
        "select source_id, job_id from publication_source_jobs order by created_at limit 1",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query("update jobs set state = 'running' where id = $1")
        .bind(publish_job)
        .execute(pool)
        .await
        .unwrap();
    let publications::Begin::Check(check) = publications::begin_check(pool, source_id, publish_job)
        .await
        .unwrap()
    else {
        panic!("the check begins")
    };
    let files = BTreeMap::from([
        (
            "statements/good.lean".to_string(),
            qed_core::git::blob_id(STATEMENT.as_bytes()),
        ),
        (
            "proofs/good.lean".to_string(),
            qed_core::git::blob_id(PROOF.as_bytes()),
        ),
    ]);
    // Before the worker publishes it, nothing of the item is on the site.
    let r = a.get("/api/v1/theorems/publication-test.proofs/main").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    publications::confirm(
        pool,
        source_id,
        check,
        &publications::Confirmation {
            licence: "Apache-2.0",
            licence_path: "LICENSE",
            licence_blob: &qed_core::git::blob_id(b"Apache"),
            licence_sha256: &qed_core::sha256_hex(b"Apache"),
            notice: Some((
                "NOTICE",
                "Each proof is credited to the GitHub account in its header.",
                &qed_core::git::blob_id(b"notice"),
            )),
            files: 3,
            lean_files: &files,
        },
    )
    .await
    .unwrap();
    let source = publications::source(pool, source_id)
        .await
        .unwrap()
        .unwrap();
    publications::settle(pool, &source, 10).await.unwrap();
    let public: Uuid = sqlx::query_scalar(
        "select v.id from verifications v join candidates c on c.id = v.candidate_id
         where c.source_id = 'published-batches' and v.visibility = 'public'",
    )
    .fetch_one(pool)
    .await
    .unwrap();

    let r = a
        .get(&format!("/api/v1/verification-batches/{batch}"))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let auth = format!("Bearer {token}");
    let r = a
        .req(
            "GET",
            &format!("/api/v1/verification-batches/{batch}"),
            &[("authorization", &auth)],
            None,
        )
        .await;
    assert_eq!(
        violations(
            &doc,
            "/api/v1/verification-batches/{id}",
            "get",
            r.status,
            &r.body
        ),
        Vec::<String>::new()
    );
    let v: Value = serde_json::from_str(&r.body).unwrap();
    let good = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["key"] == "good")
        .unwrap();
    assert_eq!(good["publication"]["state"], "published", "{}", r.body);
    assert_eq!(
        good["publication"]["theorem"],
        "/publication-test/proofs/main"
    );
    assert_eq!(
        good["publication"]["project_address"],
        "publication-test/proofs"
    );
    assert_eq!(good["publication"]["verification_id"], json!(public));

    let r = a.get("/api/v1/theorems/publication-test.proofs/main").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        violations(
            &doc,
            "/api/v1/theorems/{project}/{name}",
            "get",
            r.status,
            &r.body
        ),
        Vec::<String>::new()
    );
    let t: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(t["status"], "verified");
    assert_eq!(t["published_from"]["repository"], REPO);
    assert_eq!(t["published_from"]["licence"], "Apache-2.0");
    assert_eq!(t["published_from"]["notice"]["path"], "NOTICE");
    assert_eq!(t["reported_credit"][0]["handle"], "alice-proves");
    assert_eq!(
        t["reported_credit"][0]["url"],
        "https://github.com/alice-proves"
    );
    assert_eq!(
        t["reported_credit"][0]["reported_by"],
        json!(["Proof observer"])
    );
    assert_eq!(t["pair_files"]["proof"]["path"], "proofs/good.lean");
    let page = a
        .get(&theorem_page(&db.pool, "publication-test.proofs/main").await)
        .await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body.contains("Reported credit") && page.body.contains("@alice-proves"),
        "{}",
        page.body
    );
    assert!(
        page.body
            .contains("reported by Proof observer, not checked by QED")
    );
    assert!(
        page.body
            .contains("Each proof is credited to the GitHub account in its header.")
    );
    assert!(page.body.contains("Apache-2.0"));

    // The public verification shows the record its log entry seals, which names its attestation.
    let r = a.get(&format!("/api/v1/verifications/{public}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        violations(&doc, "/api/v1/verifications/{id}", "get", r.status, &r.body),
        Vec::<String>::new()
    );
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(
        v["publication"]["record"]["attestation_sha256"],
        v["attestation_sha256"]
    );
    assert_eq!(v["publication"]["record"]["repository"], REPO);
    let seq = v["log"]["seq"].as_i64().unwrap();
    let r = a.get(&format!("/api/v1/log/entries/{seq}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let e: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(e["seals"], "publication");
    assert_eq!(e["attestation_sha256"], v["publication"]["record_sha256"]);
    let r = a.get("/api/v1/log/entries?after=0&limit=1000").await;
    let page: Value = serde_json::from_str(&r.body).unwrap();
    let sealed: Vec<(i64, &str)> = page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["seq"].as_i64().unwrap(), e["seals"].as_str().unwrap()))
        .collect();
    assert!(
        sealed
            .iter()
            .all(|(s, what)| (*s == seq) == (*what == "publication")),
        "{sealed:?}"
    );

    // A witness that runs the files QED serves for the published verification finds QED's run
    // and agrees with it.
    let r = a
        .get(&format!("/api/v1/verifications/{public}/files/spec.json"))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let spec: Value = serde_json::from_str(&r.body).unwrap();
    let mut witnessed: Attestation = serde_json::from_value(v["attestation"].clone()).unwrap();
    let qed_core::attestation::Subject::Pair(p) = &mut witnessed.subject else {
        panic!("a pair")
    };
    p.source = spec["source"].as_str().unwrap().into();
    p.external_id = spec["external_id"].as_str().unwrap().into();
    p.origin = serde_json::from_value(spec.get("origin").cloned().unwrap_or(Value::Null)).unwrap();
    let key = qed_core::witness::generate_key();
    let kid = qed_core::log::key_id(&key.verifying_key());
    qed_core::db::witness::register(
        pool,
        &qed_core::witness::Witness {
            key_id: kid.clone(),
            display_name: "Test witness".into(),
            url: None,
            public_key: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                key.verifying_key().to_bytes(),
            ),
            operated_by_qed: false,
        },
    )
    .await
    .unwrap();
    witnessed.run.runner = kid.clone();
    witnessed.run.operated_by = "witness".into();
    let witnessed = witnessed.seal().unwrap();
    let signed = qed_core::witness::sign(
        &key,
        qed_core::witness::WitnessRun {
            schema: qed_core::witness::SCHEMA.into(),
            witness: kid,
            subject_sha256: witnessed.subject.digest().unwrap(),
            attestation: witnessed,
            declarations: declarations(),
            submitted_at: "2026-12-13T11:00:00Z".into(),
        },
    )
    .unwrap();
    let (_, agreement) = qed_core::db::witness::submit(pool, &signed).await.unwrap();
    let agreement = agreement.expect("the witness finds QED's run of the same subject");
    assert_eq!(serde_json::to_value(agreement.verdict).unwrap(), "agree");

    // The bulk copy of the log says which entry seals a publication.
    let r = a.get("/data/log.jsonl").await;
    assert_eq!(r.status, StatusCode::OK);
    let line: Value = r
        .body
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|e| e["seq"] == json!(seq))
        .unwrap();
    assert_eq!(line["seals"], "publication");
    assert_eq!(
        line["attestation_sha256"],
        v["publication"]["record_sha256"]
    );

    // The theorem page links the licence file at the commit.
    let licence_url = t["published_from"]["licence_url"]
        .as_str()
        .unwrap()
        .to_string();
    let page = a
        .get(&theorem_page(&db.pool, "publication-test.proofs/main").await)
        .await;
    assert!(
        page.body.contains(&format!("<a href=\"{licence_url}\"")),
        "{licence_url}"
    );

    // The source asks for a withdrawal: the theorem leaves the site; the verification stays.
    let withdraw = format!("/api/v1/verification-batches/{batch}/withdraw");
    let r = post(
        withdraw.clone(),
        Some(token.clone()),
        r#"{"items":["bad"],"reason":"r"}"#.into(),
    )
    .await;
    assert_eq!(
        (r.status, error(&r).0.as_str()),
        (StatusCode::CONFLICT, "publication_missing")
    );
    let r = post(
        withdraw.clone(),
        Some(token.clone()),
        r#"{"items":["good"],"reason":"The author asked."}"#.into(),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(
        violations(
            &doc,
            "/api/v1/verification-batches/{id}/withdraw",
            "post",
            r.status,
            &r.body
        ),
        Vec::<String>::new()
    );
    publications::apply_withdrawals(pool, source_id)
        .await
        .unwrap();
    let r = a.get("/api/v1/theorems/publication-test.proofs/main").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = a.get(&format!("/api/v1/verifications/{public}")).await;
    assert_eq!(r.status, StatusCode::OK, "the evidence stays");
    db.drop().await;
}
