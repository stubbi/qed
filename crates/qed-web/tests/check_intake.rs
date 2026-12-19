//! Intake of checks of submitted exports (ADR 0056, Work 7): the gate, uploads and their limits,
//! checks and their account's cap, batch items, MCP, and the intake's throughput.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode};
use qed_core::blob::BlobStore;
use qed_core::db::account_limits::Limit;
use qed_core::db::native;
use qed_core::export_check::Serving;
use qed_web::checks::Checks;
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
    blobs: Arc<tempfile::TempDir>,
    pool: sqlx::PgPool,
}

impl Site {
    fn store(&self) -> qed_core::blob::LocalBlobStore {
        qed_core::blob::LocalBlobStore::new(self.blobs.path())
    }

    /// Checks on, over the same blobs, for calling intake's functions directly.
    fn checks(&self) -> Checks {
        Checks::on(Serving::only([ENV]), Arc::new(self.store()))
    }
}

async fn site(pool: &sqlx::PgPool, on: bool) -> Site {
    site_with(pool, on, |_| {}).await
}

/// Another app on the same seeded database and blobs, its check settings changed by `f`.
async fn reopen(site: &Site, f: impl FnOnce(&mut Checks)) -> Site {
    let mut checks = site.checks();
    f(&mut checks);
    let pool = site.pool.clone();
    let app = common::app_seeded(&pool, |st| st.checks = checks).await;
    Site {
        app,
        blobs: site.blobs.clone(),
        pool,
    }
}

/// The site with checks on (or off), their settings changed by `f`.
async fn site_with(pool: &sqlx::PgPool, on: bool, f: impl FnOnce(&mut Checks)) -> Site {
    let blobs = tempfile::tempdir().expect("a blob directory");
    let store = Arc::new(qed_core::blob::LocalBlobStore::new(blobs.path()));
    let app = app_with(pool, |st| {
        if on {
            let mut checks = Checks::on(Serving::only([ENV]), store);
            f(&mut checks);
            st.checks = checks;
        }
    })
    .await;
    Site {
        app,
        blobs: Arc::new(blobs),
        pool: pool.clone(),
    }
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
            items_per_hour: Some(100_000),
            in_flight: Some(100_000),
            bytes_per_hour: Some(1 << 30),
            by: "test",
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

    // Reads say so too, and the MCP server does not list the check tools.
    for path in [
        "/api/v1/checks".to_string(),
        format!("/api/v1/checks/{}", Uuid::new_v4()),
        format!("/api/v1/checks/{}/events", Uuid::new_v4()),
        format!("/api/v1/exports/{}", sha(&bytes)),
    ] {
        let r = site
            .app
            .req("GET", &path, &[("authorization", &auth)], None)
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{path}: {}", r.body);
        assert_eq!(code(&r), "export_checks_off", "{path}");
    }
    let listed = mcp(
        &site.app,
        &auth,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    )
    .await;
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"push_native_draft"), "{names:?}");
    assert!(
        !names.contains(&"check_export") && !names.contains(&"get_check"),
        "{names:?}"
    );
    let got = mcp_call(&site.app, &auth, "get_check", json!({"id": Uuid::new_v4()})).await;
    assert_eq!(
        got["result"]["structuredContent"]["error"]["code"],
        "export_checks_off"
    );
    let connect = site.app.get("/connect.md").await.body;
    assert!(connect.contains("Not on yet"), "{connect}");

    for table in [
        "check_exports",
        "check_requests",
        "export_checks",
        "verification_batches",
        "verification_batch_checks",
    ] {
        assert_eq!(count(&db.pool, table).await, 0, "{table}");
    }
    db.drop().await;
}

async fn mcp(app: &App, auth: &str, message: Value) -> Value {
    let r = app
        .req(
            "POST",
            "/mcp",
            &[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
                ("authorization", auth),
            ],
            Some(&message.to_string()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    body(&r)
}

async fn mcp_call(app: &App, auth: &str, name: &str, arguments: Value) -> Value {
    mcp(
        app,
        auth,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}),
    )
    .await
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
    set_limits(&db.pool, owner, &[(Limit::ExportChecksInFlight, 1)]).await;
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

    // A worker runs the first, so the second waits for the cap, not for room; its deadline passes
    // with the first still in flight.
    let job = qed_core::db::jobs::claim(
        &db.pool,
        "w",
        &[qed_core::export_check::JOB_KIND.to_string()],
        &["S".to_string(), "L".to_string()],
        60,
    )
    .await
    .unwrap()
    .expect("the first check's job");
    assert_eq!(job.kind, qed_core::export_check::JOB_KIND);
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

    // Its events: the ended check, then the stream closes.
    let events = site
        .app
        .req(
            "GET",
            &format!("/api/v1/checks/{}/events", second["id"].as_str().unwrap()),
            &[("authorization", &auth), ("accept", "text/event-stream")],
            None,
        )
        .await;
    assert_eq!(events.status, StatusCode::OK, "{}", events.body);
    assert!(
        events.headers[axum::http::header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    assert!(events.body.contains("event: check"), "{}", events.body);
    assert!(
        events.body.contains(second["id"].as_str().unwrap()),
        "{}",
        events.body
    );
    assert!(events.body.contains("\"in_flight_cap\""), "{}", events.body);
    // Another account reads nothing of it.
    let (other, _) = token(&db.pool, "bob", "b").await;
    let r = site
        .app
        .req(
            "GET",
            &format!("/api/v1/checks/{}/events", second["id"].as_str().unwrap()),
            &[("authorization", &other)],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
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
        "update verification_batch_checks set check_id = null, settled_at = null,
         claimed_at = now() - interval '1 hour' where batch_id = $1",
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
    set_limits(&db.pool, owner, &[(Limit::ExportChecksInFlight, 10_000)]).await;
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
    set_limits(&db.pool, client, &[(Limit::ExportChecksInFlight, 10_000)]).await;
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

/// Wait for the next minute if this one ends soon, so that a test of a limit a minute counts
/// within one window.
async fn early_in_a_minute() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    if now % 60 > 45 {
        tokio::time::sleep(Duration::from_secs(61 - now % 60)).await;
    }
}

#[tokio::test]
async fn a_check_binds_names_only_in_its_own_accounts_namespaces() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (alice, alice_id) = token(&db.pool, "alice", "a").await;
    let (bob, _) = token(&db.pool, "bob", "b").await;
    let bytes = export("t").into_bytes();
    assert_eq!(
        put(&site.app, &bob, &bytes).await.status,
        StatusCode::CREATED
    );

    // Another account's name as the first part.
    let r = post(&site.app, &bob, &check(&sha(&bytes), "alice/pr-1")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(code(&r), "namespace_not_owned");
    // A namespace another account holds in the registry, though it starts with bob's name.
    sqlx::query("insert into registry_namespaces(name, owner_id) values ('bob/held', $1)")
        .bind(alice_id)
        .execute(&db.pool)
        .await
        .unwrap();
    let r = post(&site.app, &bob, &check(&sha(&bytes), "bob/held")).await;
    assert_eq!(code(&r), "namespace_not_owned", "{}", r.body);
    // Over MCP too.
    let mut arguments = check(&sha(&bytes), "alice/mcp-1");
    arguments["export"] = json!(export("t"));
    arguments.as_object_mut().unwrap().remove("export_sha256");
    let r = mcp_call(&site.app, &bob, "check_export", arguments).await;
    assert_eq!(
        r["result"]["structuredContent"]["error"]["code"], "namespace_not_owned",
        "{r}"
    );
    assert_eq!(count(&db.pool, "export_checks").await, 0);

    // Its own.
    let r = post(&site.app, &bob, &check(&sha(&bytes), "bob/pr-1")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(
        put(&site.app, &alice, &bytes).await.status,
        StatusCode::CREATED
    );
    let r = post(&site.app, &alice, &check(&sha(&bytes), "alice/pr-1")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);

    // A batch item in another account's namespace refuses the batch.
    let (client_auth, _) = client(&db.pool, "c").await;
    assert_eq!(
        put(&site.app, &client_auth, &bytes).await.status,
        StatusCode::CREATED
    );
    let mut stray = item("k", &sha(&bytes));
    stray["input"]["namespace"] = json!("alice/batch");
    let r = send(&site.app, &client_auth, &batch(vec![stray])).await;
    assert_eq!(code(&r), "namespace_not_owned", "{}", r.body);
    assert!(
        body(&r)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Item k")
    );
    assert_eq!(count(&db.pool, "verification_batches").await, 0);
    db.drop().await;
}

/// An upload body that yields `first`, says so on `started`, and ends when `release` is notified.
fn held(
    first: Bytes,
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
) -> Body {
    Body::from_stream(futures::stream::unfold(0u8, move |step| {
        let (first, started, release) = (first.clone(), started.clone(), release.clone());
        async move {
            match step {
                0 => {
                    started.notify_one();
                    Some((Ok::<_, std::io::Error>(first), 1))
                }
                1 => {
                    release.notified().await;
                    None
                }
                _ => None,
            }
        }
    }))
}

#[tokio::test]
async fn an_account_uploads_one_export_at_a_time_and_a_slow_one_ends_at_its_deadline() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site_with(&db.pool, true, |c| {
        c.uploads = Arc::new(tokio::sync::Semaphore::new(1));
        c.upload_wait = Duration::from_millis(200);
    })
    .await;
    let (alice, _) = token(&db.pool, "alice", "a").await;
    let (bob, _) = token(&db.pool, "bob", "b").await;
    let slow = export("slow").into_bytes();
    let (started, release) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    let holder = {
        let app = App {
            router: site.app.router.clone(),
        };
        let (sha256, alice) = (sha(&slow), alice.clone());
        let body = held(Bytes::from(slow.clone()), started.clone(), release.clone());
        tokio::spawn(async move { put_stream(&app, &alice, &sha256, body).await })
    };
    started.notified().await;

    // The same account again, by upload and by MCP: busy at once.
    let other = export("other").into_bytes();
    let r = put(&site.app, &alice, &other).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.body);
    assert_eq!(code(&r), "uploads_busy");
    assert!(r.headers.contains_key("retry-after"));
    let mut arguments = check(&sha(&other), "alice/mcp-1");
    arguments["export"] = json!(export("other"));
    arguments.as_object_mut().unwrap().remove("export_sha256");
    let r = mcp_call(&site.app, &alice, "check_export", arguments).await;
    assert_eq!(
        r["result"]["structuredContent"]["error"]["code"], "uploads_busy",
        "{r}"
    );
    // Another account waits for the process's one slot, then is told to come back.
    let t = Instant::now();
    let r = put(&site.app, &bob, &other).await;
    assert_eq!(code(&r), "uploads_busy", "{}", r.body);
    assert!(
        t.elapsed() >= Duration::from_millis(150),
        "{:?}",
        t.elapsed()
    );

    release.notify_one();
    let done = holder.await.unwrap();
    assert_eq!(done.status, StatusCode::CREATED, "{}", done.body);
    assert_eq!(
        put(&site.app, &bob, &other).await.status,
        StatusCode::CREATED
    );
    assert_eq!(
        put(&site.app, &alice, &other).await.status,
        StatusCode::CREATED
    );

    // A sender that stops sending loses its slot at the deadline, long before the idle timeout.
    let site = reopen(&site, |c| c.upload_deadline = Duration::from_millis(300)).await;
    let stuck = export("stuck").into_bytes();
    let (started, never) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    let t = Instant::now();
    let r = put_stream(
        &site.app,
        &alice,
        &sha(&stuck),
        held(Bytes::from(stuck.clone()), started, never),
    )
    .await;
    assert_eq!(r.status, StatusCode::REQUEST_TIMEOUT, "{}", r.body);
    assert_eq!(code(&r), "upload_timeout");
    assert!(r.body.contains("took longer"), "{}", r.body);
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    assert_eq!(
        put(&site.app, &alice, &stuck).await.status,
        StatusCode::CREATED
    );
    db.drop().await;
}

#[tokio::test]
async fn uploads_count_against_the_accounts_bytes_a_day() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = export("a").into_bytes();
    let b = export("b").into_bytes();
    let budget = (a.len() + b.len() - 1) as u64;
    let site = site(&db.pool, true).await;
    let (alice, alice_id) = token(&db.pool, "alice", "a").await;
    let (bob, _) = token(&db.pool, "bob", "b").await;
    set_limits(
        &db.pool,
        alice_id,
        &[(Limit::UploadBytesPerDay, budget as i64)],
    )
    .await;
    assert_eq!(put(&site.app, &alice, &a).await.status, StatusCode::CREATED);
    // b would pass the budget: by its length, while it streams, and inline.
    let declared = site
        .app
        .req_bytes(
            "PUT",
            &format!("/api/v1/exports/{}", sha(&b)),
            &[
                ("authorization", &alice),
                ("content-length", &b.len().to_string()),
            ],
            b.clone(),
        )
        .await;
    assert_eq!(
        declared.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        declared.body
    );
    assert_eq!(code(&declared), "upload_budget");
    let read = Arc::new(AtomicUsize::new(0));
    let streamed = put_stream(
        &site.app,
        &alice,
        &sha(&b),
        stream(Bytes::from(b.clone()), 1, read),
    )
    .await;
    assert_eq!(code(&streamed), "upload_budget", "{}", streamed.body);
    let mut arguments = check(&sha(&b), "alice/mcp-1");
    arguments["export"] = json!(export("b"));
    arguments.as_object_mut().unwrap().remove("export_sha256");
    let r = mcp_call(&site.app, &alice, "check_export", arguments).await;
    assert_eq!(
        r["result"]["structuredContent"]["error"]["code"], "upload_budget",
        "{r}"
    );
    // What the account uploaded already reads nothing again, and another account has its own.
    assert_eq!(put(&site.app, &alice, &a).await.status, StatusCode::OK);
    assert_eq!(put(&site.app, &bob, &b).await.status, StatusCode::CREATED);
    assert_eq!(count(&db.pool, "check_exports").await, 2);
    db.drop().await;
}

#[tokio::test]
async fn a_source_is_stored_only_for_a_check_made() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (client_auth, client_id) = client(&db.pool, "c").await;
    set_limits(
        &db.pool,
        client_id,
        &[(Limit::KernelSecondsPast30sPerMonth, 0)],
    )
    .await;
    let bytes = export("t").into_bytes();
    assert_eq!(
        put(&site.app, &client_auth, &bytes).await.status,
        StatusCode::CREATED
    );
    let refused = "theorem refused : True := trivial";
    let made = "theorem made : True := trivial";
    let mut over = item("over", &sha(&bytes));
    over["input"]["source"] = json!(refused);
    over["input"]["kernel_time"] = json!("batch");
    let mut fine = item("fine", &sha(&bytes));
    fine["input"]["source"] = json!(made);
    let r = send(&site.app, &client_auth, &batch(vec![over, fine])).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let checks = body(&r)["checks"].clone();
    assert_eq!(checks[0]["code"], "kernel_budget", "{checks}");
    assert!(checks[1]["check"]["id"].is_string(), "{checks}");
    let store = site.store();
    assert!(!store.exists(&sha(refused.as_bytes())).await.unwrap());
    assert!(store.exists(&sha(made.as_bytes())).await.unwrap());
    db.drop().await;
}

#[tokio::test]
async fn the_sweep_removes_unused_uploads_and_old_keys() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (alice, _) = token(&db.pool, "alice", "a").await;
    let (used, unused, fresh) = (
        export("used").into_bytes(),
        export("unused").into_bytes(),
        export("fresh").into_bytes(),
    );
    for e in [&used, &unused, &fresh] {
        assert_eq!(put(&site.app, &alice, e).await.status, StatusCode::CREATED);
    }
    let r = post_keyed(
        &site.app,
        &alice,
        "old-key",
        &check(&sha(&used), "alice/pr-1"),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    sqlx::query(
        "update check_exports set uploaded_at = now() - interval '8 days' where sha256 = any($1)",
    )
    .bind(vec![sha(&used), sha(&unused)])
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query("update check_requests set created_at = now() - interval '8 days'")
        .execute(&db.pool)
        .await
        .unwrap();
    // As the site runs it, with the site's privileges.
    let web = common::web_pool(&db.pool).await;
    let swept = qed_core::db::checks::sweep(&web).await.unwrap();
    assert_eq!(
        swept,
        qed_core::db::checks::Swept {
            exports: 1,
            requests: 1
        }
    );
    let left: Vec<String> = sqlx::query_scalar("select sha256 from check_exports order by sha256")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    let mut want = vec![sha(&used), sha(&fresh)];
    want.sort();
    assert_eq!(left, want);
    // The swept export is gone for the account: it uploads it again to check it.
    let r = post(&site.app, &alice, &check(&sha(&unused), "alice/pr-2")).await;
    assert_eq!(code(&r), "export_not_uploaded", "{}", r.body);
    db.drop().await;
}

#[tokio::test]
async fn two_sends_of_one_batch_make_one_check_per_item() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (auth, owner) = client(&db.pool, "c").await;
    set_limits(&db.pool, owner, &[(Limit::ExportChecksInFlight, 100)]).await;
    let bytes = export("t").into_bytes();
    assert_eq!(
        put(&site.app, &auth, &bytes).await.status,
        StatusCode::CREATED
    );
    let items: Vec<Value> = (0..10)
        .map(|i| item(&format!("k{i}"), &sha(&bytes)))
        .collect();
    let r = send(&site.app, &auth, &batch(items)).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let id = Uuid::parse_str(body(&r)["id"].as_str().unwrap()).unwrap();
    assert_eq!(count(&db.pool, "export_checks").await, 10);

    // As after a lost process: every item pending, its claim long gone. Two sends at once.
    sqlx::query(
        "update verification_batch_checks set check_id = null, settled_at = null,
         claimed_at = now() - interval '1 hour' where batch_id = $1",
    )
    .bind(id)
    .execute(&db.pool)
    .await
    .unwrap();
    let mut st = qed_web::state::AppState::new(
        common::web_pool(&db.pool).await,
        qed_web::config::Config::for_tests("unused"),
    );
    st.checks = site.checks();
    let (a, b) = tokio::join!(
        qed_web::checks::make_batch_checks(&st, owner, id),
        qed_web::checks::make_batch_checks(&st, owner, id),
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(count(&db.pool, "export_checks").await, 20);
    let pending: i64 = sqlx::query_scalar(
        "select count(*) from verification_batch_checks where batch_id = $1 and settled_at is null",
    )
    .bind(id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(pending, 0);

    // A claim another process holds now is left to it.
    sqlx::query(
        "update verification_batch_checks set check_id = null, settled_at = null,
         claimed_at = now() where batch_id = $1 and ordinal = 0",
    )
    .bind(id)
    .execute(&db.pool)
    .await
    .unwrap();
    qed_web::checks::make_batch_checks(&st, owner, id)
        .await
        .unwrap();
    assert_eq!(count(&db.pool, "export_checks").await, 20);
    db.drop().await;
}

#[tokio::test]
async fn polls_count_against_the_account_and_never_against_its_check_requests() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (alice, owner) = token(&db.pool, "alice", "a").await;
    set_limits(
        &db.pool,
        owner,
        &[
            (Limit::CheckRequestsPerMinute, 2),
            (Limit::ApiRequestsPerMinute, 10_000),
        ],
    )
    .await;
    set_limits(&db.pool, owner, &[(Limit::ExportChecksInFlight, 100)]).await;
    let bytes = export("t").into_bytes();
    assert_eq!(
        put(&site.app, &alice, &bytes).await.status,
        StatusCode::CREATED
    );
    early_in_a_minute().await;
    let first = post(&site.app, &alice, &check(&sha(&bytes), "alice/pr-1")).await;
    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.body);
    let id = body(&first)["id"].as_str().unwrap().to_string();
    // More polls than an address may send reads: they count against the account, at its limit,
    // and none against its check requests.
    for _ in 0..=qed_web::ratelimit::READ.limit {
        let r = site
            .app
            .req(
                "GET",
                &format!("/api/v1/checks/{id}"),
                &[("authorization", &alice)],
                None,
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    let second = post(&site.app, &alice, &check(&sha(&bytes), "alice/pr-2")).await;
    assert_eq!(second.status, StatusCode::ACCEPTED, "{}", second.body);
    let third = post(&site.app, &alice, &check(&sha(&bytes), "alice/pr-3")).await;
    assert_eq!(
        third.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        third.body
    );
    assert!(third.body.contains("2 check requests"), "{}", third.body);
    db.drop().await;
}

/// Set limits of `account` in the database, as QED's owner does.
async fn set_limits(pool: &sqlx::PgPool, account: Uuid, values: &[(Limit, i64)]) {
    qed_core::db::account_limits::set(
        pool,
        &qed_core::db::account_limits::Target::Account {
            id: account,
            handle: None,
        },
        &qed_core::db::account_limits::Change {
            values: values.to_vec(),
            ..Default::default()
        },
        "test",
    )
    .await
    .expect("set the account's limits");
}

async fn post_keyed(app: &App, auth: &str, key: &str, body: &Value) -> common::Resp {
    app.req(
        "POST",
        "/api/v1/checks",
        &[
            ("authorization", auth),
            ("content-type", "application/json"),
            ("idempotency-key", key),
        ],
        Some(&body.to_string()),
    )
    .await
}

#[tokio::test]
async fn an_idempotency_key_answers_the_check_it_made() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (alice, owner) = token(&db.pool, "alice", "a").await;
    let bytes = export("t").into_bytes();
    assert_eq!(
        put(&site.app, &alice, &bytes).await.status,
        StatusCode::CREATED
    );
    let request = check(&sha(&bytes), "alice/pr-1");
    let made = post_keyed(&site.app, &alice, "k-1", &request).await;
    assert_eq!(made.status, StatusCode::ACCEPTED, "{}", made.body);
    let again = post_keyed(&site.app, &alice, "k-1", &request).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    fits(&site.app, "post", "/api/v1/checks", &again).await;
    assert_eq!(body(&again)["id"], body(&made)["id"]);
    assert!(again.headers.contains_key("location"));
    assert_eq!(count(&db.pool, "export_checks").await, 1);

    let other = post_keyed(&site.app, &alice, "k-1", &check(&sha(&bytes), "alice/pr-2")).await;
    assert_eq!(
        other.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        other.body
    );
    assert_eq!(code(&other), "idempotency_key_reused");
    for bad in ["", &"k".repeat(129), "a key"] {
        let r = post_keyed(&site.app, &alice, bad, &request).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad:?}: {}", r.body);
    }
    // A refused request frees its key.
    let refused = post_keyed(
        &site.app,
        &alice,
        "k-2",
        &check(&"9".repeat(64), "alice/pr-3"),
    )
    .await;
    assert_eq!(code(&refused), "export_not_uploaded");
    assert_eq!(count(&db.pool, "check_requests").await, 1);

    // A key in use answers check_in_progress, until a lost request's minute has passed.
    use qed_core::db::checks::{Keyed, keyed};
    let web = common::web_pool(&db.pool).await;
    let digest = "d".repeat(64);
    assert_eq!(
        keyed(&web, owner, "k-3", &digest).await.unwrap(),
        Keyed::Make
    );
    assert_eq!(
        keyed(&web, owner, "k-3", &digest).await.unwrap(),
        Keyed::InProgress
    );
    assert_eq!(
        keyed(&web, owner, "k-3", &"e".repeat(64)).await.unwrap(),
        Keyed::Conflict
    );
    sqlx::query(
        "update check_requests set created_at = now() - interval '2 minutes' where key = 'k-3'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        keyed(&web, owner, "k-3", &digest).await.unwrap(),
        Keyed::Make
    );
    db.drop().await;
}

#[tokio::test]
async fn an_accounts_checks_are_read_by_an_index() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    common::seed(&db.pool).await;
    let def: Option<String> = sqlx::query_scalar(
        "select indexdef from pg_indexes where indexname = 'export_checks_owner_created'",
    )
    .fetch_optional(&db.pool)
    .await
    .unwrap();
    let def = def.expect("the index on an account's checks");
    assert!(
        def.contains("(owner_id, created_at DESC, id DESC)"),
        "{def}"
    );
    let mut conn = db.pool.acquire().await.unwrap();
    sqlx::query("set enable_seqscan = off")
        .execute(&mut *conn)
        .await
        .unwrap();
    let plan: Vec<String> = sqlx::query_scalar(
        "explain select id from export_checks where owner_id = $1 order by created_at desc, id desc limit 51",
    )
    .bind(Uuid::new_v4())
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    assert!(
        plan.join("\n").contains("export_checks_owner_created"),
        "{plan:?}"
    );
    db.drop().await;
}

/// What a run of `owner` registered, as the worker records it after a pass: a sealed verification,
/// the namespace, a module of `entries` entries (the first with two names) and its `made` check.
/// Returns the verification and the module's key.
async fn registered(
    pool: &sqlx::PgPool,
    owner: Uuid,
    namespace: &str,
    entries: i32,
) -> (Uuid, String) {
    let v: Uuid = sqlx::query_scalar(
        "insert into verifications (verifier_version, started_at, finished_at, result, attestation,
                                    attestation_sha256, kind, visibility, owner_id)
         values ('qed-verify test', now(), now(), 'pass', '{}', $1, 'export', 'private', $2)
         returning id",
    )
    .bind("f".repeat(64))
    .bind(owner)
    .fetch_one(pool)
    .await
    .expect("verification");
    let ns: i64 = sqlx::query_scalar(
        "insert into registry_namespaces (name, owner_id) values ($1, $2) returning id",
    )
    .bind(namespace)
    .bind(owner)
    .fetch_one(pool)
    .await
    .expect("namespace");
    let key = "d".repeat(64);
    let m: i64 = sqlx::query_scalar(
        "insert into registry_modules (module_sha256, environment_id, image_digest, lean_module,
             imports, namespace_id, owner_id, visibility, own_bytes, own_lines, own_declarations,
             closure_bytes, closure_lines, closure_declarations, closure_modules, depth,
             verification_id, attestation_sha256)
         values ($1, $2, 'sha256:test', 'Submission', '[]', $3, $4, 'private', 10, 1, $5, 10, 1,
                 $5, 0, 0, $6, $7)
         returning id",
    )
    .bind(&key)
    .bind(ENV)
    .bind(ns)
    .bind(owner)
    .bind(i64::from(entries))
    .bind(v)
    .bind("f".repeat(64))
    .fetch_one(pool)
    .await
    .expect("module");
    sqlx::query(
        "with e as (
             insert into registry_entries (entry_sha256, scope_owner, environment_id, kind, levels,
                 form, lines, lines_sha256, entry_refs, closure_sha256, axioms, statement, copy)
             select lpad(to_hex(g), 64, '0'), $1, $2, 'theorem', '{}', 'qed.entry/v1', 'x',
                    repeat('a', 64), '{}', repeat('b', 64), '{}', false, false
             from generate_series(0, $4 - 1) g
             returning id, entry_sha256
         ), listed as (
             insert into registry_module_entries (module_id, position, entry_id)
             select $3, ('x' || right(entry_sha256, 8))::bit(32)::int, id from e
         )
         insert into registry_constants (entry_id, position, name, kind, type_sha256)
         select id, 0, 'Sol.t' || ('x' || right(entry_sha256, 8))::bit(32)::int, 'theorem',
                repeat('c', 64)
         from e
         union all
         select id, 1, 'Sol.t0.extra', 'theorem', repeat('c', 64) from e
         where entry_sha256 = lpad('0', 64, '0')",
    )
    .bind(owner)
    .bind(ENV)
    .bind(m)
    .bind(entries)
    .execute(pool)
    .await
    .expect("entries");
    sqlx::query(
        "insert into registry_checks (module_id, verification_id, kind, environment_id,
                                      image_digest, verifier_sha256)
         values ($1, $2, 'made', $3, 'sha256:test', $4)",
    )
    .bind(m)
    .bind(v)
    .bind(ENV)
    .bind("e".repeat(64))
    .execute(pool)
    .await
    .expect("made check");
    (v, key)
}

/// End check `id` with `outcome` and the sealed verification `v`, as the worker does.
async fn end(pool: &sqlx::PgPool, id: &str, outcome: &str, v: Option<Uuid>) {
    sqlx::query(
        "update export_checks set state = 'ended', outcome = $2, ended_at = now(),
                verification_id = $3, deadline = null
         where id = $1",
    )
    .bind(Uuid::parse_str(id).unwrap())
    .bind(outcome)
    .bind(v)
    .execute(pool)
    .await
    .expect("end the check");
}

/// The gate (#358): a client learns what an ended check registered, the module and each entry's
/// `entry_sha256` with its names, from the check's answer, a list of checks and the batch's
/// status; a check that registered nothing answers null.
#[tokio::test]
async fn an_ended_check_names_the_module_and_entries_it_registered() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (auth, owner) = client(&db.pool, "c").await;
    let bytes = export("t").into_bytes();
    assert_eq!(
        put(&site.app, &auth, &bytes).await.status,
        StatusCode::CREATED
    );
    let made = post(&site.app, &auth, &check(&sha(&bytes), "batchc/run-1")).await;
    assert_eq!(made.status, StatusCode::ACCEPTED, "{}", made.body);
    let made = body(&made)["id"].as_str().unwrap().to_string();
    let none = post(&site.app, &auth, &check(&sha(&bytes), "batchc/run-2")).await;
    let none = body(&none)["id"].as_str().unwrap().to_string();
    let request = batch(vec![item("a", &sha(&bytes))]);
    let r = send(&site.app, &auth, &request).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let item_check = body(&r)["checks"][0]["check"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Not ended yet: nothing registered.
    let r = site
        .app
        .req(
            "GET",
            &format!("/api/v1/checks/{made}"),
            &[("authorization", &auth)],
            None,
        )
        .await;
    assert!(body(&r)["registry_module"].is_null(), "{}", r.body);

    let entries = qed_core::db::checks::ENTRIES_LISTED + 1;
    let (v, key) = registered(&db.pool, owner, "batchc/run-1", entries).await;
    end(&db.pool, &made, "pass", Some(v)).await;
    end(&db.pool, &item_check, "pass", Some(v)).await;
    end(&db.pool, &none, "fail", None).await;

    let r = site
        .app
        .req(
            "GET",
            &format!("/api/v1/checks/{made}"),
            &[("authorization", &auth)],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    fits(&site.app, "get", "/api/v1/checks/{id}", &r).await;
    let one = body(&r);
    let module = &one["registry_module"];
    assert_eq!(module["module_sha256"], key.as_str(), "{one}");
    assert_eq!(module["lean_module"], "Submission");
    assert_eq!(module["namespace"], "batchc/run-1");
    assert_eq!(module["entry_count"], i64::from(entries));
    let listed = one["entries"].as_array().unwrap();
    assert_eq!(
        listed.len(),
        entries as usize,
        "its own answer lists every entry"
    );
    assert_eq!(listed[0]["entry_sha256"], "0".repeat(64));
    assert_eq!(listed[0]["names"], json!(["Sol.t0", "Sol.t0.extra"]));
    assert_eq!(listed[1]["names"], json!(["Sol.t1"]));
    assert_eq!(listed[0]["kind"], "theorem");
    assert_eq!(listed[0]["statement"], false);

    let r = site
        .app
        .req(
            "GET",
            &format!("/api/v1/checks/{none}"),
            &[("authorization", &auth)],
            None,
        )
        .await;
    let nothing = body(&r);
    assert!(nothing["registry_module"].is_null(), "{nothing}");
    assert_eq!(nothing["entries"], json!([]));

    // A list and the batch's status list at most ENTRIES_LISTED entries a check.
    let r = site
        .app
        .req("GET", "/api/v1/checks", &[("authorization", &auth)], None)
        .await;
    let page = body(&r);
    let in_list = page["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == made.as_str())
        .unwrap();
    assert_eq!(
        in_list["registry_module"]["entry_count"],
        i64::from(entries)
    );
    assert_eq!(
        in_list["entries"].as_array().unwrap().len(),
        qed_core::db::checks::ENTRIES_LISTED as usize
    );
    let again = send(&site.app, &auth, &request).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    let item = &body(&again)["checks"][0]["check"];
    assert_eq!(
        item["registry_module"]["module_sha256"],
        key.as_str(),
        "{item}"
    );
    assert_eq!(
        item["entries"].as_array().unwrap().len(),
        qed_core::db::checks::ENTRIES_LISTED as usize
    );
    assert_eq!(item["entries"][0]["entry_sha256"], "0".repeat(64));
    db.drop().await;
}
