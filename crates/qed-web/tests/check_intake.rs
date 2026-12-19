//! Intake of checks of submitted exports (ADR 0056, Work 7): the gate, uploads and their limits,
//! checks and their account's cap, batch items, MCP, and the intake's throughput.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode};
use qed_core::db::native;
use qed_core::export_check::Serving;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

use common::{App, app_with, fresh_db};

/// A fixture environment whose id `QED_EXPORT_CHECKS` can name.
const ENV: &str = "v4.36.0-54500a67";

fn export(name: &str) -> String {
    format!(
        concat!(
            r#"{{"meta":{{"exporter":{{"name":"qed-export","version":"qed.delta-export/v1"}},"format":{{"version":"3.1.0"}},"lean":{{"githash":"abc","version":"4.33.1"}},"qed":{{"delta":"qed.delta-export/v1","imports":[["Init"],["Challenge"]],"module":["Submission"]}}}}}}"#,
            "\n",
            r#"{{"in":1,"str":{{"pre":0,"str":"{}"}}}}"#,
            "\n",
            r#"{{"ie":0,"sort":0}}"#,
            "\n",
            r#"{{"thm":{{"name":1,"levelParams":[],"type":0,"value":0,"all":[1]}}}}"#,
            "\n"
        ),
        name
    )
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn check(sha256: &str, namespace: &str) -> Value {
    json!({
        "environment": ENV,
        "export_sha256": sha256,
        "module": "Submission",
        "source": "theorem t : True := trivial",
        "namespace": namespace,
    })
}

struct Site {
    app: App,
    _blobs: tempfile::TempDir,
}

async fn site(pool: &sqlx::PgPool, on: bool) -> Site {
    let blobs = tempfile::tempdir().expect("a blob directory");
    let store = Arc::new(qed_core::blob::LocalBlobStore::new(blobs.path()));
    let app = app_with(pool, |st| {
        if on {
            st.checks = qed_web::checks::Checks::on(Serving::only([ENV]), store);
        }
    })
    .await;
    Site { app, _blobs: blobs }
}

async fn token(pool: &sqlx::PgPool, name: &str, fill: &str) -> (String, Uuid) {
    let token = format!("qed_{}", fill.repeat(64));
    native::issue_token(pool, name, &qed_core::sha256_hex(token.as_bytes()))
        .await
        .expect("a token");
    let id = sqlx::query_scalar("select id from identities where handle = $1")
        .bind(format!("qed:{name}"))
        .fetch_one(pool)
        .await
        .expect("its identity");
    (format!("Bearer {token}"), id)
}

async fn client(pool: &sqlx::PgPool, fill: &str) -> (String, Uuid) {
    let owner: Uuid = sqlx::query_scalar(
        "insert into identities(kind,handle,display_name) values ('agent',$1,'b') returning id",
    )
    .bind(format!("qed:batch{fill}"))
    .fetch_one(pool)
    .await
    .expect("identity");
    let token = format!("qedv_{}", fill.repeat(64));
    qed_core::db::verification_batches::issue(
        pool,
        qed_core::db::verification_batches::Grant {
            owner,
            environments: &[ENV.to_string()],
            items_per_hour: 10_000,
            in_flight: 10_000,
            bytes_per_hour: 1 << 30,
        },
        &qed_core::sha256_hex(token.as_bytes()),
    )
    .await
    .expect("client");
    (format!("Bearer {token}"), owner)
}

async fn put(app: &App, auth: &str, bytes: &[u8]) -> common::Resp {
    app.req_bytes(
        "PUT",
        &format!("/api/v1/exports/{}", sha(bytes)),
        &[("authorization", auth)],
        bytes.to_vec(),
    )
    .await
}

async fn post(app: &App, auth: &str, body: &Value) -> common::Resp {
    app.req(
        "POST",
        "/api/v1/checks",
        &[
            ("authorization", auth),
            ("content-type", "application/json"),
        ],
        Some(&body.to_string()),
    )
    .await
}

/// Whether `r`, the answer to `method template`, fits the schema the OpenAPI document gives it,
/// strictly: a field the API sends without describing it fails.
async fn fits(app: &App, method: &str, template: &str, r: &common::Resp) {
    let doc: Value = serde_json::from_str(&app.get("/api/openapi.json").await.body).unwrap();
    let schema = &doc["paths"][template][method]["responses"][r.status.as_u16().to_string()]["content"]
        ["application/json"]["schema"];
    assert!(
        !schema.is_null(),
        "{method} {template}: {} is not documented",
        r.status
    );
    let value: Value = serde_json::from_str(&r.body).unwrap();
    let problems: Vec<String> =
        qed_web::schema_check::check(&value, schema, &doc, qed_web::schema_check::Mode::Strict)
            .into_iter()
            .map(|v| v.message)
            .collect();
    assert!(problems.is_empty(), "{method} {template}: {problems:?}");
}

fn code(r: &common::Resp) -> String {
    let v: Value = serde_json::from_str(&r.body).unwrap_or_default();
    v["error"]["code"].as_str().unwrap_or_default().to_string()
}

fn body(r: &common::Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|_| panic!("JSON: {}", r.body))
}

async fn count(pool: &sqlx::PgPool, table: &str) -> i64 {
    sqlx::query_scalar(&format!("select count(*) from {table}"))
        .fetch_one(pool)
        .await
        .expect("a count")
}

#[tokio::test]
async fn while_off_every_surface_says_so_and_records_nothing() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, false).await;
    let (auth, _) = token(&db.pool, "alice", "a").await;
    let bytes = export("t").into_bytes();

    // A token comes first: without one the answer is the same as for any private endpoint.
    let anonymous = site
        .app
        .req_bytes(
            "PUT",
            &format!("/api/v1/exports/{}", sha(&bytes)),
            &[],
            bytes.clone(),
        )
        .await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
    assert_eq!(code(&anonymous), "authentication_required");

    let r = put(&site.app, &auth, &bytes).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(code(&r), "export_checks_off");
    assert!(
        body(&r)["error"]["next"]
            .as_str()
            .unwrap()
            .contains("/drafts")
    );
    let r = post(&site.app, &auth, &check(&sha(&bytes), "alice/pr-1")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(code(&r), "export_checks_off");

    let (client_auth, _) = client(&db.pool, "c").await;
    let batch = json!({"schema":"qed.verification-batch/v1",
        "request_id": Uuid::new_v4().to_string(),
        "items":[{"key":"k","environment":ENV,"input":{"kind":"export","export_sha256":sha(&bytes),
            "module":"Submission","source":"x","namespace":"batchc/run-1"}}]});
    let r = site
        .app
        .req(
            "POST",
            "/api/v1/verification-batches",
            &[
                ("authorization", &client_auth),
                ("content-type", "application/json"),
            ],
            Some(&batch.to_string()),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(code(&r), "export_checks_off");
    for table in [
        "check_exports",
        "export_checks",
        "verification_batches",
        "verification_batch_checks",
    ] {
        assert_eq!(count(&db.pool, table).await, 0, "{table}");
    }
    db.drop().await;
}

/// A body that yields `chunks` chunks of `chunk`, counting how many the site read.
fn stream(chunk: Bytes, chunks: usize, read: Arc<AtomicUsize>) -> Body {
    Body::from_stream(futures::stream::iter((0..chunks).map(move |_| {
        read.fetch_add(1, Ordering::SeqCst);
        Ok::<_, std::io::Error>(chunk.clone())
    })))
}

async fn put_stream(app: &App, auth: &str, sha256: &str, body: Body) -> common::Resp {
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/api/v1/exports/{sha256}"))
        .header("host", "qedsquare.com")
        .header("authorization", auth)
        .body(body)
        .expect("request");
    let response = app.router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .expect("body")
        .to_bytes();
    common::Resp {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).to_string(),
        bytes: bytes.len(),
        millis: 0,
    }
}

#[tokio::test]
async fn uploads_are_refused_at_the_first_limit_while_they_stream() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (auth, _) = token(&db.pool, "alice", "a").await;
    let (other, _) = token(&db.pool, "bob", "b").await;
    let bytes = export("t").into_bytes();

    // Idempotent per account: the same bytes again read nothing and answer the same.
    let first = put(&site.app, &auth, &bytes).await;
    assert_eq!(first.status, StatusCode::CREATED, "{}", first.body);
    assert_eq!(body(&first)["declarations"], 1);
    assert_eq!(body(&first)["module"], "Submission");
    let again = put(&site.app, &auth, &bytes).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(body(&again)["sha256"], body(&first)["sha256"]);
    let read = site
        .app
        .req(
            "GET",
            &format!("/api/v1/exports/{}", sha(&bytes)),
            &[("authorization", &auth)],
            None,
        )
        .await;
    assert_eq!(read.status, StatusCode::OK);
    fits(&site.app, "put", "/api/v1/exports/{sha256}", &first).await;
    fits(&site.app, "put", "/api/v1/exports/{sha256}", &again).await;
    fits(&site.app, "get", "/api/v1/exports/{sha256}", &read).await;
    // Another account's upload is not this account's: it uploads its own.
    let theirs = site
        .app
        .req(
            "GET",
            &format!("/api/v1/exports/{}", sha(&bytes)),
            &[("authorization", &other)],
            None,
        )
        .await;
    assert_eq!(theirs.status, StatusCode::NOT_FOUND);

    // The address names another export.
    let wrong = site
        .app
        .req_bytes(
            "PUT",
            &format!("/api/v1/exports/{}", "0".repeat(64)),
            &[("authorization", &auth)],
            bytes.clone(),
        )
        .await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST, "{}", wrong.body);

    // A declared length over the limit is refused before a byte is read.
    let declared = site
        .app
        .req_bytes(
            "PUT",
            &format!("/api/v1/exports/{}", "1".repeat(64)),
            &[("authorization", &auth), ("content-length", "16777217")],
            Vec::new(),
        )
        .await;
    assert_eq!(declared.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(code(&declared), "export_too_large");

    // 40 MiB of valid lines with no length: refused once 16 MiB passed, not at the end.
    let mut line = export("t").lines().next().unwrap().to_string();
    line.push('\n');
    let mut chunk = line.clone();
    let name = format!(
        "{{\"in\":1,\"str\":{{\"pre\":0,\"str\":\"{}\"}}}}\n",
        "x".repeat(1000)
    );
    while chunk.len() < (1 << 20) {
        chunk.push_str(&name);
    }
    let first_chunk = Bytes::from(chunk);
    let rest = Bytes::from(name.repeat((1 << 20) / name.len()));
    let read = Arc::new(AtomicUsize::new(0));
    let counter = read.clone();
    let body = Body::from_stream(futures::stream::iter((0..40).map(move |i| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok::<_, std::io::Error>(if i == 0 {
            first_chunk.clone()
        } else {
            rest.clone()
        })
    })));
    let r = put_stream(&site.app, &auth, &"2".repeat(64), body).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.body);
    assert_eq!(code(&r), "export_too_large");
    let n = read.load(Ordering::SeqCst);
    assert!((16..=18).contains(&n), "read {n} chunks of 1 MiB");

    // A line that never ends: refused once it passed 1 MiB.
    let read = Arc::new(AtomicUsize::new(0));
    let body = stream(Bytes::from(vec![b'x'; 64 << 10]), 100, read.clone());
    let r = put_stream(&site.app, &auth, &"3".repeat(64), body).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.body);
    assert_eq!(code(&r), "export_line_too_long");
    let n = read.load(Ordering::SeqCst);
    assert!((16..=18).contains(&n), "read {n} chunks of 64 KiB");

    // A compiled module is never taken.
    let olean = b"olean\x01\x02\x03".to_vec();
    let r = put(&site.app, &auth, &olean).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(code(&r), "compiled_file_refused");

    assert_eq!(count(&db.pool, "check_exports").await, 1);
    db.drop().await;
}

#[tokio::test]
async fn a_check_is_made_within_the_limits_and_read_by_its_account_only() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (auth, _) = token(&db.pool, "alice", "a").await;
    let (other, _) = token(&db.pool, "bob", "b").await;
    let bytes = export("t").into_bytes();
    let sha256 = sha(&bytes);

    // Refused before any work: nothing is recorded for these.
    let r = post(&site.app, &auth, &check(&sha256, "alice/pr-1")).await;
    assert_eq!(code(&r), "export_not_uploaded", "{}", r.body);
    assert_eq!(
        put(&site.app, &auth, &bytes).await.status,
        StatusCode::CREATED
    );
    let mut big = check(&sha256, "alice/pr-1");
    big["source"] = json!("x".repeat((256 << 10) + 1));
    let r = post(&site.app, &auth, &big).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.body);
    assert_eq!(code(&r), "source_too_large");
    let mut olean = check(&sha256, "alice/pr-1");
    olean["olean"] = json!("AAAA");
    let r = post(&site.app, &auth, &olean).await;
    assert_eq!(code(&r), "invalid_check", "{}", r.body);
    let mut stray = check(&sha256, "alice/pr-1");
    stray["imports"] = json!({"Mathlib": "c".repeat(64)});
    let r = post(&site.app, &auth, &stray).await;
    assert_eq!(code(&r), "invalid_check", "{}", r.body);
    let mut unknown = check(&sha256, "alice/pr-1");
    unknown["imports"] = json!({"Challenge": "c".repeat(64)});
    let r = post(&site.app, &auth, &unknown).await;
    assert_eq!(code(&r), "registry_module_unknown", "{}", r.body);
    let mut elsewhere = check(&sha256, "alice/pr-1");
    elsewhere["environment"] = json!("v4.36.0-ca45ccf8");
    let r = post(&site.app, &auth, &elsewhere).await;
    assert_eq!(code(&r), "export_checks_off", "{}", r.body);
    assert_eq!(count(&db.pool, "export_checks").await, 0);

    let r = post(&site.app, &auth, &check(&sha256, "alice/pr-1")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let made = body(&r);
    assert_eq!(made["state"], "started");
    assert_eq!(made["via"], "rest");
    assert_eq!(made["module"], "Submission");
    let id = made["id"].as_str().unwrap().to_string();
    assert_eq!(r.headers["location"], format!("/api/v1/checks/{id}"));
    fits(&site.app, "post", "/api/v1/checks", &r).await;

    let mine = site
        .app
        .req(
            "GET",
            &format!("/api/v1/checks/{id}"),
            &[("authorization", &auth)],
            None,
        )
        .await;
    assert_eq!(mine.status, StatusCode::OK);
    assert_eq!(body(&mine)["export_sha256"], sha256);
    fits(&site.app, "get", "/api/v1/checks/{id}", &mine).await;
    let theirs = site
        .app
        .req(
            "GET",
            &format!("/api/v1/checks/{id}"),
            &[("authorization", &other)],
            None,
        )
        .await;
    assert_eq!(theirs.status, StatusCode::NOT_FOUND);
    let none = site
        .app
        .req("GET", &format!("/api/v1/checks/{id}"), &[], None)
        .await;
    assert_eq!(none.status, StatusCode::UNAUTHORIZED);

    let list = site
        .app
        .req(
            "GET",
            "/api/v1/checks?state=started&limit=10",
            &[("authorization", &auth)],
            None,
        )
        .await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    assert_eq!(body(&list)["checks"].as_array().unwrap().len(), 1);
    fits(&site.app, "get", "/api/v1/checks", &list).await;
    assert!(body(&list)["next_cursor"].is_null());
    let empty = site
        .app
        .req("GET", "/api/v1/checks", &[("authorization", &other)], None)
        .await;
    assert_eq!(body(&empty)["checks"].as_array().unwrap().len(), 0);
    let bad = site
        .app
        .req(
            "GET",
            "/api/v1/checks?state=done",
            &[("authorization", &auth)],
            None,
        )
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    let typo = site
        .app
        .req(
            "GET",
            "/api/v1/checks?states=ended",
            &[("authorization", &auth)],
            None,
        )
        .await;
    assert_eq!(typo.status, StatusCode::BAD_REQUEST);
    db.drop().await;
}

#[tokio::test]
async fn over_the_cap_a_check_waits_and_ends_at_its_deadline() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (auth, owner) = token(&db.pool, "alice", "a").await;
    qed_core::db::export_checks::set_limits(&db.pool, owner, Some(1), None)
        .await
        .expect("a cap of 1");
    let bytes = export("t").into_bytes();
    assert_eq!(
        put(&site.app, &auth, &bytes).await.status,
        StatusCode::CREATED
    );
    let first = body(&post(&site.app, &auth, &check(&sha(&bytes), "alice/pr-1")).await);
    assert_eq!(first["state"], "started", "{first}");
    let second = post(&site.app, &auth, &check(&sha(&bytes), "alice/pr-2")).await;
    fits(&site.app, "post", "/api/v1/checks", &second).await;
    let second = body(&second);
    assert_eq!(second["state"], "queued", "{second}");
    let created: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(second["created_at"].clone()).unwrap();
    let deadline: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(second["deadline"].clone()).unwrap();
    let wait = (deadline - created).num_seconds();
    assert!((59..=61).contains(&wait), "waits {wait} s");

    // Its deadline passes with the first still in flight.
    sqlx::query("update export_checks set deadline = now() - interval '1 second' where id = $1")
        .bind(Uuid::parse_str(second["id"].as_str().unwrap()).unwrap())
        .execute(&db.pool)
        .await
        .unwrap();
    qed_core::db::export_checks::expire_queued(&db.pool)
        .await
        .unwrap();
    let ended = site
        .app
        .req(
            "GET",
            &format!("/api/v1/checks/{}", second["id"].as_str().unwrap()),
            &[("authorization", &auth)],
            None,
        )
        .await;
    fits(&site.app, "get", "/api/v1/checks/{id}", &ended).await;
    let ended = body(&ended);
    assert_eq!(ended["state"], "ended", "{ended}");
    assert_eq!(ended["outcome"], "in_flight_cap");
    assert_eq!(ended["code"], "in_flight_cap");
    assert!(ended["verification_id"].is_null());
    db.drop().await;
}

fn batch(items: Vec<Value>) -> Value {
    json!({"schema":"qed.verification-batch/v1","request_id": Uuid::new_v4().to_string(),"items": items})
}

fn item(key: &str, sha256: &str) -> Value {
    json!({"key": key, "environment": ENV, "input": {"kind":"export","export_sha256": sha256,
        "module":"Submission","source":"theorem t : True := trivial","namespace":"batchc/run-1"}})
}

async fn send(app: &App, auth: &str, batch: &Value) -> common::Resp {
    app.req(
        "POST",
        "/api/v1/verification-batches",
        &[
            ("authorization", auth),
            ("content-type", "application/json"),
        ],
        Some(&batch.to_string()),
    )
    .await
}

#[tokio::test]
async fn batch_items_are_checks_on_the_batch_path() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (auth, _) = client(&db.pool, "c").await;
    let a = export("a").into_bytes();
    let b = export("b").into_bytes();
    // The client's credential uploads too.
    assert_eq!(put(&site.app, &auth, &a).await.status, StatusCode::CREATED);
    assert_eq!(put(&site.app, &auth, &b).await.status, StatusCode::CREATED);

    // An item whose export was not uploaded refuses the batch whole.
    let missing = send(
        &site.app,
        &auth,
        &batch(vec![item("a", &sha(&a)), item("x", &"9".repeat(64))]),
    )
    .await;
    assert_eq!(
        missing.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        missing.body
    );
    assert_eq!(code(&missing), "export_not_uploaded");
    assert!(
        body(&missing)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Item x")
    );
    assert_eq!(count(&db.pool, "verification_batches").await, 0);

    let request = batch(vec![item("a", &sha(&a)), item("b", &sha(&b))]);
    let r = send(&site.app, &auth, &request).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    fits(&site.app, "post", "/api/v1/verification-batches", &r).await;
    let status = body(&r);
    let checks = status["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 2, "{status}");
    for (c, key) in checks.iter().zip(["a", "b"]) {
        assert_eq!(c["key"], key);
        assert_eq!(c["pending"], false);
        assert_eq!(c["check"]["via"], "batch", "{c}");
    }
    // The same request again answers the same checks and makes none.
    let again = send(&site.app, &auth, &request).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(body(&again)["checks"], status["checks"]);
    assert_eq!(count(&db.pool, "export_checks").await, 2);

    // A pending item, as after a lost process, is made when the request is sent again.
    let pending = batch(vec![item("p", &sha(&a))]);
    let r = send(&site.app, &auth, &pending).await;
    let batch_id = Uuid::parse_str(body(&r)["id"].as_str().unwrap()).unwrap();
    sqlx::query(
        "update verification_batch_checks set check_id = null, settled_at = null where batch_id = $1",
    )
    .bind(batch_id)
    .execute(&db.pool)
    .await
    .unwrap();
    let r = send(&site.app, &auth, &pending).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(body(&r)["checks"][0]["pending"], false);
    assert_eq!(count(&db.pool, "export_checks").await, 4);
    db.drop().await;
}

#[tokio::test]
async fn mcp_checks_an_inline_export_and_reads_it_back() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (auth, _) = token(&db.pool, "alice", "a").await;
    let call = |name: &str, arguments: Value| {
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}})
            .to_string()
    };
    let headers = [
        ("content-type", "application/json"),
        ("accept", "application/json, text/event-stream"),
        ("authorization", auth.as_str()),
    ];
    let mut arguments = check(&sha(export("m").as_bytes()), "alice/mcp-1");
    arguments.as_object_mut().unwrap().remove("export_sha256");
    arguments["export"] = json!(export("m"));
    let r = site
        .app
        .req(
            "POST",
            "/mcp",
            &headers,
            Some(&call("check_export", arguments)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let made = body(&r)["result"]["structuredContent"].clone();
    assert_eq!(made["via"], "mcp", "{}", r.body);
    assert_eq!(made["export_sha256"], sha(export("m").as_bytes()));
    let r = site
        .app
        .req(
            "POST",
            "/mcp",
            &headers,
            Some(&call("get_check", json!({"id": made["id"]}))),
        )
        .await;
    assert_eq!(body(&r)["result"]["structuredContent"]["id"], made["id"]);
    assert_eq!(count(&db.pool, "check_exports").await, 1);
    db.drop().await;
}

/// What the web tier takes, in one process on the test database: check requests one after
/// another, and batch items 100 a batch. Written to the job summary in CI.
#[tokio::test]
async fn intake_throughput() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (auth, owner) = token(&db.pool, "alice", "a").await;
    qed_core::db::export_checks::set_limits(&db.pool, owner, Some(10_000), None)
        .await
        .unwrap();
    let bytes = export("t").into_bytes();
    assert_eq!(
        put(&site.app, &auth, &bytes).await.status,
        StatusCode::CREATED
    );
    const SINGLE: usize = 200;
    let t = Instant::now();
    for i in 0..SINGLE {
        let r = post(
            &site.app,
            &auth,
            &check(&sha(&bytes), &format!("alice/run-{i}")),
        )
        .await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    }
    let single = SINGLE as f64 / t.elapsed().as_secs_f64();

    let (client_auth, client) = client(&db.pool, "c").await;
    qed_core::db::export_checks::set_limits(&db.pool, client, Some(10_000), None)
        .await
        .unwrap();
    assert_eq!(
        put(&site.app, &client_auth, &bytes).await.status,
        StatusCode::CREATED
    );
    const BATCHES: usize = 5;
    let t = Instant::now();
    for _ in 0..BATCHES {
        let items = (0..100)
            .map(|i| item(&format!("k{i}"), &sha(&bytes)))
            .collect();
        let r = send(&site.app, &client_auth, &batch(items)).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    }
    let batched = (BATCHES * 100) as f64 / t.elapsed().as_secs_f64();
    assert_eq!(
        count(&db.pool, "export_checks").await as usize,
        SINGLE + BATCHES * 100
    );
    let report = format!(
        "### Check intake throughput (one process, sequential)\n\n| Path | Checks a second |\n| --- | --- |\n| POST /api/v1/checks | {single:.0} |\n| Batch items, 100 a batch | {batched:.0} |\n"
    );
    // Straight to stderr, which the test harness does not capture, so the CI log shows it too.
    let _ = std::io::Write::write_all(&mut std::io::stderr(), report.as_bytes());
    if let Ok(path) = std::env::var("GITHUB_STEP_SUMMARY") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(path) {
            let _ = writeln!(f, "{report}");
        }
    }
    db.drop().await;
}
