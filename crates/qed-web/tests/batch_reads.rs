//! Batch reads and field selection (issue #7): `POST /api/v1/theorems/batch` and MCP
//! `get_theorems`, `POST /api/v1/statements/find/batch` and MCP `find_statements`, `fields=` on
//! every read of records, and `detail` on the MCP tools. Needs `DATABASE_URL`; without it each
//! test prints a note and passes.

mod common;

use std::collections::BTreeSet;

use axum::http::StatusCode;
use common::*;
use qed_web::ratelimit::{Clock, RateLimiter};
use qed_web::responses as r;
use qed_web::select::Selectable;
use serde_json::{Value, json};

/// A request from the client address `ip`, so that each part of a test has its own limits.
async fn send(a: &App, method: &str, path: &str, body: Option<Value>, ip: &str) -> Resp {
    let body = body.map(|b| b.to_string());
    a.req(
        method,
        path,
        &[
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
            ("mcp-protocol-version", "2025-06-18"),
            ("x-forwarded-for", ip),
        ],
        body.as_deref(),
    )
    .await
}

fn json(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", r.body))
}

/// The `result` of an MCP tool call.
async fn tool(a: &App, name: &str, args: Value, ip: &str) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": args}});
    json(&send(a, "POST", "/mcp", Some(body), ip).await)["result"].clone()
}

fn keys(v: &Value) -> BTreeSet<String> {
    v.as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| n.to_string()).collect()
}

fn remaining(r: &Resp) -> u32 {
    r.headers
        .get("ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("no ratelimit-remaining: {:?}", r.headers))
}

/// A clock that never moves, so that a test that counts requests never crosses into a new
/// rate-limit window.
struct Fixed;

impl Clock for Fixed {
    fn now(&self) -> u64 {
        // Ten seconds into a minute and into an hour: a window has 50 seconds left.
        1_797_998_410
    }
}

/// The seeded app with a rate limiter on the fixed clock.
async fn app_on_fixed_clock(db: &Db) -> App {
    app_with(&db.pool, |st| {
        st.limiter = RateLimiter::with_clock(Box::new(Fixed))
    })
    .await
}

/// `count` listed theorems as batch references, by slug order.
async fn listed(db: &Db, count: i64) -> Vec<(String, String)> {
    sqlx::query_as(
        "select p.slug, t.name from theorems t join projects p on p.id = t.project_id
         where t.status in ('verified', 'conditional') and t.visibility = 'public'
         order by t.slug limit $1",
    )
    .bind(count)
    .fetch_all(&db.pool)
    .await
    .expect("theorems")
}

fn refs(names: &[(String, String)]) -> Vec<Value> {
    names
        .iter()
        .map(|(p, n)| json!({"project": p, "name": n}))
        .collect()
}

#[tokio::test]
async fn a_theorem_batch_answers_each_reference_in_order() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let ip = "10.7.0.1";
    let failed: String =
        sqlx::query_scalar("select slug from theorems where status = 'failed' limit 1")
            .fetch_one(&db.pool)
            .await
            .expect("a failed theorem");
    let (failed_project, failed_name) = failed.split_once('/').expect("slug");
    let asked = json!([
        {"project": "MATHLIB", "name": "Nat.exists_infinite_primes"},
        {"project": failed_project, "name": failed_name},
        {"project": "mathlib", "name": "Nat.no_such"},
        {"project": "mathlb", "name": "Nat.exists_infinite_primes"},
        {"project": "mathlib", "name": " "},
        {"project": "qed-dev-native", "name": "QedNative.fib_thirty"},
        {"project": "mathlib", "name": "Nat.exists_infinite_primes"},
    ]);
    let r = send(
        &a,
        "POST",
        "/api/v1/theorems/batch",
        Some(json!({"theorems": asked})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.headers.get("cache-control").and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let items = json(&r)["items"].as_array().expect("items").clone();
    assert_eq!(items.len(), 7, "one answer per reference");

    // A record in a batch is the record GET answers, field for field.
    for (i, path) in [
        (
            0,
            "/api/v1/theorems/mathlib/Nat.exists_infinite_primes".to_string(),
        ),
        (1, format!("/api/v1/theorems/{failed}")),
        (
            5,
            "/api/v1/theorems/qed-dev-native/QedNative.fib_thirty".to_string(),
        ),
        (
            6,
            "/api/v1/theorems/mathlib/Nat.exists_infinite_primes".to_string(),
        ),
    ] {
        let one = json(&send(&a, "GET", &path, None, ip).await);
        assert_eq!(items[i], one, "item {i} differs from {path}");
    }
    // The failed theorem has no passing run; checked_at is the date of the run behind failed.
    assert_eq!(items[1]["status"], "failed");
    assert!(items[1]["last_verified_at"].is_null(), "{}", items[1]);
    assert_eq!(
        items[1]["checked_at"],
        items[1]["verification"]["finished_at"]
    );
    assert!(items[1]["checked_at"].is_string());
    assert_eq!(
        items[0]["checked_at"],
        items[0]["verification"]["finished_at"]
    );

    // A missing theorem, an unknown project and an empty name each answer an error in place.
    let e = &items[2]["error"];
    assert_eq!(e["code"], "not_found", "{e}");
    assert_eq!(e["message"], "QED has no theorem Nat.no_such in mathlib.");
    assert!(
        e["next"]
            .as_str()
            .unwrap_or("")
            .contains("GET /api/v1/theorems?q=Nat.no_such"),
        "{e}"
    );
    assert!(e["did_you_mean"].is_array(), "{e}");
    assert_eq!(keys(&items[2]), set(&["error"]));
    let e = &items[3]["error"];
    assert_eq!(e["code"], "not_found", "{e}");
    assert_eq!(e["message"], "QED has no project mathlb.");
    assert_eq!(e["did_you_mean"][0], "mathlib", "{e}");
    assert_eq!(items[4]["error"]["code"], "bad_request");

    // fields picks the same fields of each record; errors stay whole.
    let r = send(
        &a,
        "POST",
        "/api/v1/theorems/batch",
        Some(json!({"theorems": asked, "fields": "name,runs"})),
        ip,
    )
    .await;
    let picked = json(&r)["items"].as_array().expect("items").clone();
    for i in [0, 1, 5, 6] {
        assert_eq!(
            keys(&picked[i]),
            set(&["name", "runs", "status", "checked_at", "polarity"]),
            "{}",
            picked[i]
        );
        for k in keys(&picked[i]) {
            assert_eq!(picked[i][&k], items[i][&k], "item {i} field {k}");
        }
    }
    assert_eq!(picked[2], items[2]);
    assert_eq!(picked[3], items[3]);

    // Over MCP the batch is concise unless asked otherwise, and next names a tool.
    let res = tool(&a, "get_theorems", json!({"theorems": asked}), ip).await;
    assert_ne!(res["isError"], true, "{res}");
    let concise = res["structuredContent"]["items"]
        .as_array()
        .expect("items")
        .clone();
    let want: BTreeSet<String> = r::TheoremRecord::shape()
        .concise_fields()
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(
        want,
        set(&[
            "checked_at",
            "name",
            "nonstandard_axioms",
            "polarity",
            "project",
            "statement",
            "status",
            "url"
        ])
    );
    for i in [0, 1, 5, 6] {
        assert_eq!(keys(&concise[i]), want, "{}", concise[i]);
        for k in &want {
            assert_eq!(concise[i][k], items[i][k], "item {i} field {k}");
        }
    }
    assert_eq!(
        concise[5]["nonstandard_axioms"],
        items[5]["nonstandard_axioms"]
    );
    assert_eq!(concise[5]["status"], "conditional");
    assert!(
        concise[2]["error"]["next"]
            .as_str()
            .unwrap_or("")
            .contains("Call search_theorems"),
        "{}",
        concise[2]
    );
    let full = tool(
        &a,
        "get_theorems",
        json!({"theorems": asked, "detail": "full"}),
        ip,
    )
    .await;
    assert_eq!(full["structuredContent"]["items"][0], items[0]);
    db.drop().await;
}

/// Each field of a theorem record and of a verification reads the same alone as in the full
/// record: the queries a record skips for the fields it does not send never leave an empty value
/// in one it sends.
#[tokio::test]
async fn every_field_alone_reads_as_in_the_full_record() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    // A theorem that uses listed theorems, is used by one, has two runs, a DOI and two reviews.
    let slug = "mathlib/liouville_liouvilleNumber";
    let (id, hash): (uuid::Uuid, String) = sqlx::query_as(
        "update theorems set statement_sha256 = repeat('cd', 32) where slug = $1
         returning id, statement_sha256",
    )
    .bind(slug)
    .fetch_one(&db.pool)
    .await
    .expect("the theorem");
    sqlx::query(
        "insert into dois (id, doi, entry_kind, entry_id, subject, state, next_attempt_at, reserved_at,
                           registered_at, updated_at)
         values (gen_random_uuid(), '10.82995/qed.2612.batch', 'theorem', $1, $2, 'registered', now(), now(), now(), now())",
    )
    .bind(id)
    .bind(&hash)
    .execute(&db.pool)
    .await
    .expect("doi");
    for provider in ["anthropic", "openai"] {
        let request: uuid::Uuid = sqlx::query_scalar(
            "insert into review_requests (id, theorem_id, statement_sha256, provider, model, prompt_version,
                                          state, next_attempt_at, created_at, updated_at)
             values (gen_random_uuid(), $1, $2, $3, $3 || '-model', 'statement-review/1', 'done', now(), now(), now())
             returning id",
        )
        .bind(id)
        .bind(&hash)
        .bind(provider)
        .fetch_one(&db.pool)
        .await
        .expect("request");
        sqlx::query(
            "insert into reviews (id, request_id, theorem_id, statement_sha256, provider, model, model_version,
                                  prompt_version, prompt_sha256, inputs_sha256, outcome, faithful, output,
                                  raw_output, input_tokens, output_tokens, cost_micro_usd, started_at, completed_at)
             values (gen_random_uuid(), $1, $2, $3, $4, $4 || '-model', $4 || '-model-1', 'statement-review/1',
                     repeat('0', 64), repeat('1', 64), 'valid', 'yes',
                     jsonb_build_object('faithful', 'yes', 'summary', 'A summary', 'issues', '[]'::jsonb),
                     '{}', 10, 10, 1, now(), now())",
        )
        .bind(request)
        .bind(id)
        .bind(&hash)
        .bind(provider)
        .execute(&db.pool)
        .await
        .expect("review");
    }
    let ip = "10.7.0.2";
    let path = format!("/api/v1/theorems/{slug}");
    let full = json(&send(&a, "GET", &path, None, ip).await);
    assert_eq!(full["doi"], "10.82995/qed.2612.batch", "{full}");
    assert_eq!(
        full["model_reviews"]["items"].as_array().map(Vec::len),
        Some(2)
    );
    assert!(
        full["uses_listed"]
            .as_array()
            .is_some_and(|u| !u.is_empty())
    );
    assert!(full["used_by"]["total"].as_i64().is_some_and(|n| n > 0));
    assert!(full["runs"].as_array().is_some_and(|r| r.len() > 1));
    let shape = r::TheoremRecord::shape();
    assert_eq!(keys(&full), shape.fields.iter().cloned().collect());
    let always: BTreeSet<String> = shape.always.iter().cloned().collect();
    assert_eq!(always, set(&["checked_at", "polarity", "status"]));
    let (project, name) = slug.split_once('/').expect("slug");
    for f in &shape.fields {
        let one = json(&send(&a, "GET", &format!("{path}?fields={f}"), None, ip).await);
        let mut want = always.clone();
        want.insert(f.clone());
        assert_eq!(keys(&one), want, "fields={f}");
        assert_eq!(one[f], full[f], "fields={f}");
        let batch = json(
            &send(
                &a,
                "POST",
                "/api/v1/theorems/batch",
                Some(json!({"theorems": [{"project": project, "name": name}], "fields": f})),
                ip,
            )
            .await,
        );
        assert_eq!(batch["items"][0], one, "batch fields={f}");
    }

    let vid = full["verification"]["id"].as_str().expect("id").to_string();
    let vpath = format!("/api/v1/verifications/{vid}");
    let vfull = json(&send(&a, "GET", &vpath, None, ip).await);
    let shape = r::VerificationRecord::shape();
    assert_eq!(keys(&vfull), shape.fields.iter().cloned().collect());
    for f in &shape.fields {
        let one = json(&send(&a, "GET", &format!("{vpath}?fields={f}"), None, ip).await);
        assert_eq!(one[f], vfull[f], "verification fields={f}");
        assert!(one["result"].is_string() && one["finished_at"].is_string());
    }
    db.drop().await;
}

#[tokio::test]
async fn fields_trim_every_read_and_refuse_unknown_names() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let ip = "10.7.0.3";
    let vid: String = sqlx::query_scalar(
        "select v.id::text from verifications v join log_entries l on l.verification_id = v.id
         where v.visibility = 'public' order by l.seq limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a verification");
    let submission: String = sqlx::query_scalar("select id::text from submissions limit 1")
        .fetch_one(&db.pool)
        .await
        .expect("a submission");
    let statement =
        "statement=theorem+t+(n+:+%E2%84%95)+:+%E2%88%83+p%2C+n+%E2%89%A4+p+%E2%88%A7+Nat.Prime+p";
    // (path with fields, where the records are, the keys each record keeps)
    let theorem = ["name", "status", "checked_at", "polarity"];
    let cases: Vec<(String, Option<&str>, Vec<&str>)> = vec![
        (
            "/api/v1/theorems?q=prime&fields=name".into(),
            Some("items"),
            theorem.to_vec(),
        ),
        (
            "/api/v1/theorems?project=mathlib&sort=last_verified&fields=name".into(),
            Some("items"),
            theorem.to_vec(),
        ),
        (
            "/api/v1/theorems/mathlib/Nat.exists_infinite_primes?fields=name,%20statement".into(),
            None,
            vec!["name", "statement", "status", "checked_at", "polarity"],
        ),
        (
            format!("/api/v1/statements/find?{statement}&fields=name"),
            Some("exact"),
            vec!["name", "match", "status", "checked_at", "polarity"],
        ),
        (
            format!("/api/v1/verifications/{vid}?fields=reason"),
            None,
            vec!["reason", "result", "finished_at"],
        ),
        (
            "/api/v1/projects?fields=slug".into(),
            Some("items"),
            vec!["slug"],
        ),
        (
            "/api/v1/projects/mathlib?fields=name".into(),
            None,
            vec!["name"],
        ),
        (
            "/api/v1/sources?fields=id".into(),
            Some("items"),
            vec!["id"],
        ),
        (
            "/api/v1/sources/mathlib?fields=name".into(),
            None,
            vec!["name"],
        ),
        ("/api/v1/fields?fields=id".into(), Some("items"), vec!["id"]),
        (
            "/api/v1/log/entries?fields=seq".into(),
            Some("entries"),
            vec!["seq", "result", "logged_at"],
        ),
        (
            "/api/v1/log/entries/1?fields=seq".into(),
            None,
            vec!["seq", "result", "logged_at"],
        ),
        (
            format!("/api/v1/submissions/{submission}?fields=id"),
            None,
            vec!["id", "state", "finished"],
        ),
        (
            format!("/api/v1/submissions/{submission}?fields=not_listed"),
            None,
            vec!["not_listed", "state", "finished"],
        ),
    ];
    for (path, at, want) in &cases {
        let r = send(&a, "GET", path, None, ip).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
        let v = json(&r);
        let records: Vec<Value> = match at {
            Some(k) => v[*k].as_array().expect("records").clone(),
            None => vec![v.clone()],
        };
        assert!(!records.is_empty(), "{path}");
        for rec in &records {
            assert_eq!(keys(rec), set(want), "{path}: {rec}");
        }
        // The list around the records stays whole.
        if *at == Some("items") && path.starts_with("/api/v1/theorems?") {
            assert!(
                v.get("next_cursor").is_some() && v.get("order").is_some(),
                "{v}"
            );
        }
        if *at == Some("exact") {
            assert!(v["note"].is_string() && v["answer"].is_string(), "{v}");
            for s in v["similar"].as_array().expect("similar") {
                assert_eq!(
                    keys(s),
                    set(&["name", "match", "score", "status", "checked_at", "polarity"])
                );
            }
        }
        // An unknown field is refused with the fields the record has.
        let bad = format!("{}fields=nope", path.split("fields=").next().expect("path"));
        let r = send(&a, "GET", &bad, None, ip).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.body);
        let e = &json(&r)["error"];
        assert_eq!(e["code"], "bad_request", "{bad}: {e}");
        assert!(
            e["message"]
                .as_str()
                .unwrap_or("")
                .starts_with("There is no field nope in a"),
            "{bad}: {e}"
        );
        for k in want {
            assert!(
                e["next"].as_str().unwrap_or("").contains(k),
                "{bad}: next does not name {k}: {e}"
            );
        }
    }
    let r = send(
        &a,
        "POST",
        "/api/v1/statements/find",
        Some(json!({"statement": "theorem t (n : ℕ) : ∃ p, n ≤ p ∧ Nat.Prime p", "fields": "project"})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        keys(&json(&r)["exact"][0]),
        set(&["project", "match", "status", "checked_at", "polarity"])
    );
    // Each theorem a submission names carries its status and the date of the run behind it.
    let failed_submission: String = sqlx::query_scalar(
        "select s.id::text from submissions s join verifications v on v.candidate_id = s.candidate_id
         join theorems t on t.latest_verification_id = v.id where t.status = 'failed' limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a submission with a failed theorem");
    let v = json(
        &send(
            &a,
            "GET",
            &format!("/api/v1/submissions/{failed_submission}?fields=not_listed"),
            None,
            ip,
        )
        .await,
    );
    let items = v["not_listed"].as_array().expect("not_listed");
    assert!(!items.is_empty(), "{v}");
    for t in items {
        assert!(
            t["status"].is_string() && t["checked_at"].is_string(),
            "a theorem without its run's date: {t}"
        );
    }
    // A near miss is named.
    let r = send(
        &a,
        "GET",
        "/api/v1/theorems?q=prime&fields=name,verified_at",
        None,
        ip,
    )
    .await;
    let e = json(&r)["error"].clone();
    assert_eq!(
        e["did_you_mean"],
        json!(["first_verified_at", "last_verified_at"]),
        "{e}"
    );
    assert!(
        e["next"]
            .as_str()
            .unwrap_or("")
            .ends_with("checked_at, polarity and status come in every answer."),
        "{e}"
    );
    // The log head, the status and the version are not reads of records.
    let r = send(&a, "GET", "/api/v1/log/head?fields=seq", None, ip).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("Unknown parameter fields."), "{}", r.body);
    db.drop().await;
}

#[tokio::test]
async fn a_statement_batch_answers_each_statement_in_order() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let ip = "10.7.0.4";
    let asked = json!([
        {"statement": "theorem t (n : ℕ) : ∃ p, n ≤ p ∧ Nat.Prime p"},
        {},
        {"statement": "hello"},
        {"type_sha256": "zz"},
        {"statement": "theorem t {p : ℕ} : Nat.Prime p → 2 ≤ p"},
        {"statement": "theorem t : 2 ^ 10 = 1024"},
    ]);
    let r = send(
        &a,
        "POST",
        "/api/v1/statements/find/batch",
        Some(json!({"statements": asked})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let items = json(&r)["items"].as_array().expect("items").clone();
    assert_eq!(items.len(), 6);
    // Each answer is what the single form answers with limit 3.
    for i in [0, 2, 4, 5] {
        let mut one = asked[i].clone();
        one["limit"] = json!(3);
        let single = json(&send(&a, "POST", "/api/v1/statements/find", Some(one), ip).await);
        assert_eq!(items[i], single, "statement {i}");
        assert!(items[i]["similar"].as_array().is_some_and(|s| s.len() <= 3));
    }
    assert!(
        items[0]["answer"]
            .as_str()
            .unwrap_or("")
            .starts_with("Probably.")
    );
    assert_eq!(items[2]["parsed"], false);
    assert!(
        items[4]["answer"]
            .as_str()
            .unwrap_or("")
            .starts_with("Probably."),
        "{}",
        items[4]
    );
    assert_eq!(items[1]["error"]["code"], "bad_request");
    assert_eq!(
        items[1]["error"]["message"],
        "Give a Lean statement or a hash."
    );
    assert_eq!(
        items[3]["error"]["message"],
        "type_sha256 is not 64 hexadecimal digits."
    );
    // A limit of its own applies to every answer.
    let r = send(
        &a,
        "POST",
        "/api/v1/statements/find/batch",
        Some(json!({"statements": [asked[0]], "limit": 1, "fields": "name"})),
        ip,
    )
    .await;
    let v = json(&r);
    assert!(
        v["items"][0]["similar"]
            .as_array()
            .is_some_and(|s| s.len() <= 1),
        "{v}"
    );
    assert_eq!(
        keys(&v["items"][0]["exact"][0]),
        set(&["name", "match", "status", "checked_at", "polarity"])
    );
    assert!(v["items"][0]["note"].is_string());

    // Over MCP each answer is concise unless asked otherwise: no note, concise theorems.
    let res = tool(&a, "find_statements", json!({"statements": asked}), ip).await;
    assert_ne!(res["isError"], true, "{res}");
    let concise = res["structuredContent"]["items"]
        .as_array()
        .expect("items")
        .clone();
    assert_eq!(concise.len(), 6);
    assert_eq!(
        keys(&concise[0]),
        set(&["answer", "parsed", "exact", "similar", "disproved"])
    );
    let want: BTreeSet<String> = r::MatchedItem::shape()
        .concise_fields()
        .iter()
        .map(|s| s.to_string())
        .filter(|k| k != "score")
        .collect();
    assert_eq!(keys(&concise[0]["exact"][0]), want);
    assert_eq!(concise[1], items[1]);
    let full = tool(
        &a,
        "find_statements",
        json!({"statements": asked, "detail": "full"}),
        ip,
    )
    .await;
    assert_eq!(full["structuredContent"]["items"][0], items[0]);
    db.drop().await;
}

#[tokio::test]
async fn batch_sizes_and_bodies_are_checked() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app_on_fixed_clock(&db).await;
    let ip = "10.7.0.5";
    let one = json!({"project": "mathlib", "name": "Nat.exists_infinite_primes"});
    let many = |n: usize, item: &Value| Value::Array(vec![item.clone(); n]);
    for (path, body, says) in [
        (
            "/api/v1/theorems/batch",
            json!({"theorems": []}),
            "theorems is empty.",
        ),
        (
            "/api/v1/theorems/batch",
            json!({"theorems": many(101, &one)}),
            "theorems has 101 items; a batch takes at most 100.",
        ),
        (
            "/api/v1/theorems/batch",
            json!({"theorems": [one], "field": "name"}),
            "unknown field `field`",
        ),
        (
            "/api/v1/theorems/batch",
            json!({"theorems": [one], "fields": "name,nope"}),
            "There is no field nope in a theorem.",
        ),
        (
            "/api/v1/statements/find/batch",
            json!({"statements": []}),
            "statements is empty.",
        ),
        (
            "/api/v1/statements/find/batch",
            json!({"statements": many(51, &json!({"statement": "theorem t : True"}))}),
            "statements has 51 items; a batch takes at most 50.",
        ),
        (
            "/api/v1/statements/find/batch",
            json!({"statements": [{"statement": "theorem t : True"}], "limit": 0}),
            "limit 0 is out of range.",
        ),
    ] {
        let r = send(&a, "POST", path, Some(body.clone()), ip).await;
        assert_eq!(
            r.status,
            StatusCode::BAD_REQUEST,
            "{path} {body}: {}",
            r.body
        );
        let e = &json(&r)["error"];
        assert_eq!(e["code"], "bad_request");
        assert!(
            e["message"].as_str().unwrap_or("").contains(says),
            "{path}: {e}"
        );
        assert!(!e["next"].as_str().unwrap_or("").is_empty(), "{path}: {e}");
    }
    // Each refused request counted one read, as a GET does, and nothing more.
    let r = send(&a, "GET", "/api/v1/fields", None, ip).await;
    assert_eq!(remaining(&r), 592, "seven refused requests and this read");

    for (args, says) in [
        (json!({"theorems": []}), "theorems is empty."),
        (
            json!({"theorems": many(101, &one)}),
            "theorems has 101 items; a batch takes at most 100.",
        ),
        (
            json!({"theorems": [{"project": "mathlib"}]}),
            "theorems.0.name is required.",
        ),
        (
            json!({"theorems": [one], "detail": "short"}),
            "detail must be one of concise, full",
        ),
    ] {
        let res = tool(&a, "get_theorems", args.clone(), ip).await;
        assert_eq!(res["isError"], true, "{args}: {res}");
        let e = &res["structuredContent"]["error"];
        assert_eq!(e["code"], "bad_request", "{args}: {e}");
        assert!(
            e["message"].as_str().unwrap_or("").contains(says),
            "{args}: {e}"
        );
    }
    let res = tool(
        &a,
        "find_statements",
        json!({"statements": many(51, &json!({"statement": "theorem t : True"}))}),
        ip,
    )
    .await;
    assert_eq!(res["isError"], true, "{res}");
    db.drop().await;
}

#[tokio::test]
async fn batches_count_one_read_per_item() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app_on_fixed_clock(&db).await;
    let hundred = refs(&listed(&db, 100).await);
    assert_eq!(hundred.len(), 100);
    let batch = |n: usize| json!({"theorems": hundred[..n], "fields": "name"});

    // REST: each reference is one read of the 600 a minute.
    let ip = "10.7.0.6";
    for k in 1..=5u32 {
        let r = send(&a, "POST", "/api/v1/theorems/batch", Some(batch(100)), ip).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        assert_eq!(remaining(&r), 600 - 100 * k);
        // The clock stands ten seconds into its minute.
        assert_eq!(
            r.headers
                .get("ratelimit-reset")
                .and_then(|v| v.to_str().ok()),
            Some("50")
        );
    }
    let r = send(
        &a,
        "POST",
        "/api/v1/statements/find/batch",
        Some(json!({"statements": vec![json!({"statement": "theorem t : 2 ^ 10 = 1024"}); 45]})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(remaining(&r), 55);
    let r = send(
        &a,
        "POST",
        "/api/v1/statements/find",
        Some(json!({"statement": "theorem t : 2 ^ 10 = 1024"})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(remaining(&r), 54, "POST statements/find counts one read");
    // A batch that does not fit is refused whole and takes nothing beyond its request's one read.
    let r = send(&a, "POST", "/api/v1/theorems/batch", Some(batch(100)), ip).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.body);
    let e = &json(&r)["error"];
    assert_eq!(e["code"], "rate_limited");
    assert_eq!(
        e["message"],
        "This batch counts as 100 reads, and this address has 53 of its 600 reads a minute left for this window."
    );
    assert!(
        e["next"]
            .as_str()
            .unwrap_or("")
            .starts_with("Send at most 53 now, or wait"),
        "{e}"
    );
    assert!(r.headers.get("retry-after").is_some());
    // The refused batch took its request's one read and nothing more: 53 fit.
    let r = send(&a, "POST", "/api/v1/theorems/batch", Some(batch(53)), ip).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(remaining(&r), 0);
    let r = send(&a, "POST", "/api/v1/theorems/batch", Some(batch(1)), ip).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(
        json(&r)["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("has used its 600 reads a minute"),
        "{}",
        r.body
    );

    // MCP: a call counts one request, and a batch one per reference, of the 300 a minute.
    let ip = "10.7.0.7";
    let call = |n: usize| json!({"theorems": hundred[..n]});
    for _ in 0..2 {
        let res = tool(&a, "get_theorems", call(100), ip).await;
        assert_ne!(res["isError"], true, "{res}");
    }
    let res = tool(&a, "get_theorems", call(60), ip).await;
    assert_ne!(res["isError"], true, "{res}");
    // 260 used: this call takes one, and its other 99 do not fit in the 39 left.
    let res = tool(&a, "get_theorems", call(100), ip).await;
    assert_eq!(res["isError"], true, "{res}");
    assert_eq!(
        res["structuredContent"]["error"]["message"],
        "This batch counts as 100 requests, and this address has 39 of its 300 MCP requests a minute left for this window."
    );
    let res = tool(&a, "get_theorems", call(39), ip).await;
    assert_ne!(res["isError"], true, "39 fit: {res}");
    // Now the HTTP request itself is over the limit.
    let r = send(
        &a,
        "POST",
        "/mcp",
        Some(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.body);
    assert_eq!(json(&r)["error"]["code"], "rate_limited");
    assert!(r.headers.get("retry-after").is_some());
    db.drop().await;
}

/// The answers for the four agent tasks of docs/web-status.md stay small. The numbers are bytes of
/// `structuredContent` against the seeded registry; docs/web-status.md has them before and after.
#[tokio::test]
async fn concise_answers_stay_small() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let ip = "10.7.0.8";
    let size = |v: &Value| v["structuredContent"].to_string().len();
    let names: Vec<(String, String)> = sqlx::query_as(
        "select p.slug, t.name from theorems t join projects p on p.id = t.project_id
         where p.slug = 'mathlib' and t.status in ('verified', 'conditional') order by t.name limit 20",
    )
    .fetch_all(&db.pool)
    .await
    .expect("names");
    let mut one_by_one = 0;
    for (p, n) in &names {
        one_by_one += size(&tool(&a, "get_theorem", json!({"project": p, "name": n}), ip).await);
    }
    let batch = size(&tool(&a, "get_theorems", json!({"theorems": refs(&names)}), ip).await);
    let statement = size(
        &tool(
            &a,
            "find_statement",
            json!({"statement": "theorem t (n : ℕ) : ∃ p, n ≤ p ∧ Nat.Prime p"}),
            ip,
        )
        .await,
    );
    let vid: String = sqlx::query_scalar(
        "select v.latest_verification_id::text from theorems v join projects p on p.id = v.project_id
         where p.slug = 'qed-dev-examples' limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a run");
    let run = size(
        &tool(
            &a,
            "get_verification",
            json!({"id": vid, "detail": "concise"}),
            ip,
        )
        .await,
    );
    let run_full = size(&tool(&a, "get_verification", json!({"id": vid}), ip).await);
    let search = size(&tool(&a, "search_theorems", json!({"query": "prime"}), ip).await);
    eprintln!(
        "20 names: {one_by_one} one by one, {batch} in a batch; statement {statement}; run {run} (full {run_full}); search {search}"
    );
    assert!(batch * 10 < one_by_one, "{batch} vs {one_by_one}");
    assert!(batch <= 9_500, "20 names: {batch} bytes");
    assert!(statement <= 1_600, "find_statement: {statement} bytes");
    assert!(run <= 1_400, "get_verification concise: {run} bytes");
    assert!(run * 10 < run_full, "{run} vs {run_full}");
    // The test server has a Lean checker, so a search also lists up to five theorems found by
    // meaning.
    assert!(search <= 6_500, "search_theorems: {search} bytes");
    db.drop().await;
}

/// Whatever a request sends, the work it causes before it counts is small: a long `fields` value
/// is refused by its length on every endpoint, and names, slugs and queries are bounded before any
/// query or search runs on them (review round 1, R1-1).
#[tokio::test]
async fn long_inputs_are_refused_cheaply() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let ip = "10.7.0.9";
    let huge = "x".repeat(1_000_000);
    let one = json!({"project": "mathlib", "name": "Nat.exists_infinite_primes"});
    for (path, body) in [
        (
            "/api/v1/theorems/batch",
            json!({"theorems": [one], "fields": huge}),
        ),
        (
            "/api/v1/statements/find",
            json!({"statement": "theorem t : True", "fields": huge}),
        ),
        (
            "/api/v1/statements/find/batch",
            json!({"statements": [{"statement": "theorem t : True"}], "fields": huge}),
        ),
    ] {
        let r = send(&a, "POST", path, Some(body), ip).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{path}");
        let e = &json(&r)["error"];
        assert_eq!(
            e["message"], "fields is 1000000 characters long; QED reads at most 1000.",
            "{path}"
        );
        assert!(
            r.body.len() < 2_000,
            "{path} echoes the input: {} bytes",
            r.body.len()
        );
        // The request counted against the read limit before its body was read.
        assert!(r.headers.get("ratelimit-remaining").is_some(), "{path}");
    }
    let r = send(
        &a,
        "GET",
        &format!("/api/v1/theorems?q=prime&fields={}", "y".repeat(50_000)),
        None,
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // A search query, a project slug and a name are bounded before QED looks anything up.
    let r = send(
        &a,
        "GET",
        &format!("/api/v1/theorems?q={}", "a+b".repeat(200)),
        None,
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert!(
        r.body
            .contains("The query is 600 characters long; QED reads at most 300."),
        "{}",
        r.body
    );
    let res = tool(
        &a,
        "search_theorems",
        json!({"query": "a ".repeat(200)}),
        ip,
    )
    .await;
    assert_eq!(
        res["structuredContent"]["error"]["code"], "bad_request",
        "{res}"
    );
    let r = send(
        &a,
        "POST",
        "/api/v1/theorems/batch",
        Some(json!({"theorems": [
            {"project": "mathlib", "name": "x".repeat(1_001)},
            {"project": "m".repeat(201), "name": "Nat.exists_infinite_primes"},
            one,
        ]})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let items = json(&r)["items"].clone();
    assert_eq!(
        items[0]["error"]["message"],
        "The name is 1001 characters long; QED reads at most 1000."
    );
    assert_eq!(
        items[1]["error"]["message"],
        "The project is 201 characters long; QED reads at most 200."
    );
    assert_eq!(items[2]["name"], "Nat.exists_infinite_primes");
    let r = send(
        &a,
        "GET",
        &format!("/api/v1/theorems/mathlib/{}", "x".repeat(1_001)),
        None,
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // A body over 2 MB names the limit.
    let r = send(
        &a,
        "POST",
        "/api/v1/statements/find/batch",
        Some(json!({"statements": [{"statement": "z".repeat(2_200_000)}]})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let e = &json(&r)["error"];
    assert_eq!(
        e["message"],
        "The body is larger than 2 MB, the most QED reads."
    );
    assert!(
        e["next"].as_str().unwrap_or("").contains("split a batch"),
        "{e}"
    );
    db.drop().await;
}

/// A NUL character in one reference or statement answers that item's error; the batch answers the
/// others, and no read answers 503 for it (review round 1, R1-3).
#[tokio::test]
async fn a_nul_character_is_the_callers_error() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let ip = "10.7.0.10";
    let one = json!({"project": "mathlib", "name": "Nat.exists_infinite_primes"});
    let r = send(
        &a,
        "POST",
        "/api/v1/theorems/batch",
        Some(json!({"theorems": [
            one,
            {"project": "mathlib", "name": "a\u{0}b"},
            {"project": "math\u{0}lib", "name": "x"},
        ], "fields": "name"})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let items = json(&r)["items"].clone();
    assert_eq!(items[0]["name"], "Nat.exists_infinite_primes");
    assert_eq!(items[1]["error"]["code"], "bad_request");
    assert_eq!(
        items[1]["error"]["message"],
        "The name holds a NUL character."
    );
    assert_eq!(
        items[2]["error"]["message"],
        "The project holds a NUL character."
    );
    let res = tool(
        &a,
        "get_theorems",
        json!({"theorems": [one, {"project": "mathlib", "name": "a\u{0}b"}]}),
        ip,
    )
    .await;
    assert_ne!(res["isError"], true, "{res}");
    assert_eq!(
        res["structuredContent"]["items"][1]["error"]["code"],
        "bad_request"
    );

    let r = send(
        &a,
        "POST",
        "/api/v1/statements/find/batch",
        Some(json!({"statements": [
            {"statement": "theorem t : 2 ^ 10 = 1024"},
            {"statement": "theorem t : a\u{0} = b"},
        ]})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let items = json(&r)["items"].clone();
    assert!(items[0]["answer"].is_string());
    assert_eq!(
        items[1]["error"]["message"],
        "The statement holds a NUL character."
    );

    for path in [
        "/api/v1/theorems/mathlib/a%00b",
        "/api/v1/theorems?q=a%00b",
        "/api/v1/projects/a%00b",
        "/api/v1/sources/a%00b",
        "/api/v1/statements/find?statement=theorem+t+%3A+a%00",
    ] {
        let r = send(&a, "GET", path, None, ip).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{path}: {}", r.body);
        assert_eq!(json(&r)["error"]["code"], "bad_request", "{path}");
    }
    // Under the checks, a value Postgres refuses as text is the caller's error, never a 503.
    let e: qed_web::api::ApiError = sqlx::query("select $1::text")
        .bind("a\0b")
        .execute(&db.pool)
        .await
        .expect_err("Postgres refuses NUL")
        .into();
    assert_eq!(e.code, "bad_request");
    db.drop().await;
}

/// A method an endpoint does not take answers the API's JSON error with the methods it takes
/// (review round 1, R1-5).
#[tokio::test]
async fn a_wrong_method_names_the_right_one() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    for (method, path, want) in [
        (
            "GET",
            "/api/v1/theorems/batch",
            "Send POST /api/v1/theorems/batch.",
        ),
        (
            "GET",
            "/api/v1/statements/find/batch",
            "Send POST /api/v1/statements/find/batch.",
        ),
        (
            "GET",
            "/api/v1/submissions",
            "Send POST /api/v1/submissions.",
        ),
        ("POST", "/api/v1/theorems", "Send GET /api/v1/theorems."),
        (
            "DELETE",
            "/api/v1/statements/find",
            "Send GET or POST /api/v1/statements/find.",
        ),
        (
            "POST",
            "/api/v1/theorems/mathlib/Nat.Prime.two_le",
            "Send GET /api/v1/theorems/{project}/{name}.",
        ),
    ] {
        let r = send(&a, method, path, None, "10.7.0.11").await;
        assert_eq!(
            r.status,
            StatusCode::METHOD_NOT_ALLOWED,
            "{method} {path}: {}",
            r.body
        );
        let e = &json(&r)["error"];
        assert_eq!(e["code"], "method_not_allowed", "{method} {path}");
        assert!(
            e["next"].as_str().unwrap_or("").starts_with(want),
            "{method} {path}: {e}"
        );
        assert!(r.headers.get("allow").is_some(), "{method} {path}");
    }
    db.drop().await;
}

/// The batch bodies take `fields` as a string or an array, and a miss names each suggestion by
/// project and name only (review round 1, R1-9 and R1-7).
#[tokio::test]
async fn batch_bodies_take_field_arrays_and_keep_misses_small() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let ip = "10.7.0.12";
    let r = send(
        &a,
        "POST",
        "/api/v1/theorems/batch",
        Some(json!({"theorems": [
            {"project": "mathlib", "name": "Nat.exists_infinite_primes"},
            {"project": "mathlib", "name": "Nat.no_such"},
        ], "fields": ["name", "statement"]})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let items = json(&r)["items"].clone();
    assert_eq!(
        keys(&items[0]),
        set(&["name", "statement", "status", "checked_at", "polarity"])
    );
    let near = items[1]["error"]["did_you_mean"]
        .as_array()
        .expect("did_you_mean");
    assert!(!near.is_empty());
    for n in near {
        assert_eq!(keys(n), set(&["project", "name"]), "{n}");
    }
    let r = send(
        &a,
        "POST",
        "/api/v1/statements/find/batch",
        Some(json!({"statements": [{"statement": "theorem t : 2 ^ 10 = 1024"}], "fields": ["project", "nope"]})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(
        r.body.contains("There is no field nope in a theorem."),
        "{}",
        r.body
    );
    // A single read keeps its full suggestions.
    let r = send(&a, "GET", "/api/v1/theorems/mathlib/Nat.no_such", None, ip).await;
    assert!(json(&r)["error"]["did_you_mean"][0]["api_url"].is_string());
    db.drop().await;
}

/// A theorem's concise and always-sent fields are the same in a list item and in a record, and
/// the docs agents read name each concise field (review round 1, R1-8).
#[test]
fn concise_fields_agree_and_the_docs_name_them() {
    let item = r::TheoremItem::shape();
    let record = r::TheoremRecord::shape();
    assert_eq!(item.concise_fields(), record.concise_fields());
    assert_eq!(item.always, record.always);
    let mcp = include_str!("../../../docs/mcp.md");
    let skill = include_str!("../../../skill/qed/SKILL.md");
    let api = include_str!("../../../docs/api.md");
    for (doc, text) in [
        ("docs/mcp.md", mcp),
        ("skill/qed/SKILL.md", skill),
        ("docs/api.md", api),
    ] {
        assert!(
            !text.contains("issue #7"),
            "{doc} dates a change by an issue"
        );
    }
    // docs/api.md names what each record keeps whatever fields names.
    for shape in [
        item,
        r::VerificationRecord::shape(),
        r::LogEntry::shape(),
        r::Submission::shape(),
    ] {
        for f in &shape.always {
            assert!(
                api.contains(&format!("`{f}`")),
                "docs/api.md does not name {f}, which a {} always sends",
                shape.record
            );
        }
    }
    let detail = mcp
        .split("## Detail")
        .nth(1)
        .and_then(|s| s.split("\n## ").next())
        .expect("docs/mcp.md has a Detail section");
    for (shape, docs) in [
        (
            item,
            vec![("docs/mcp.md", detail), ("skill/qed/SKILL.md", skill)],
        ),
        (
            r::VerificationRecord::shape(),
            vec![("docs/mcp.md", detail)],
        ),
        (r::Project::shape(), vec![("docs/mcp.md", detail)]),
        (r::Build::shape(), vec![("docs/mcp.md", detail)]),
        (r::Submission::shape(), vec![("docs/mcp.md", detail)]),
    ] {
        for f in shape.concise_fields() {
            for (doc, text) in &docs {
                assert!(
                    text.contains(&format!("`{f}`")),
                    "{doc} does not name the concise field {f} of a {}",
                    shape.record
                );
            }
        }
    }
}

/// Limits count characters, as the published schemas' `maxLength` does: a query or statement of
/// Lean symbols within the limit is never refused (review round 2, R2-1).
#[tokio::test]
async fn limits_count_characters_as_the_schemas_do() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let ip = "10.7.0.13";
    // 225 characters, 375 bytes: within q's maxLength of 300.
    let q = "∀ x ∈ ℕ, ".repeat(25);
    assert!(q.chars().count() <= 300 && q.len() > 300);
    let path = format!(
        "/api/v1/theorems?q={}",
        percent_encoding::utf8_percent_encode(&q, percent_encoding::NON_ALPHANUMERIC)
    );
    let r = send(&a, "GET", &path, None, ip).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let res = tool(&a, "search_theorems", json!({"query": q}), ip).await;
    assert_ne!(res["isError"], true, "{res}");
    // 301 such characters are refused, in characters.
    let over = "∀".repeat(301);
    let res = tool(&a, "search_theorems", json!({"query": over}), ip).await;
    assert_eq!(res["isError"], true, "{res}");
    let r = send(
        &a,
        "GET",
        &format!(
            "/api/v1/theorems?q={}",
            percent_encoding::utf8_percent_encode(&over, percent_encoding::NON_ALPHANUMERIC)
        ),
        None,
        ip,
    )
    .await;
    assert!(
        r.body
            .contains("The query is 301 characters long; QED reads at most 300."),
        "{}",
        r.body
    );
    // A statement of 14,416 characters and more than 20,000 bytes: within its maxLength of 20,000.
    let statement = format!("theorem t : {}", "∀ n : ℕ, n ≤ n → ".repeat(848));
    assert!(statement.chars().count() < 20_000 && statement.len() > 20_000);
    let r = send(
        &a,
        "POST",
        "/api/v1/statements/find",
        Some(json!({"statement": statement, "limit": 1})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = send(
        &a,
        "POST",
        "/api/v1/statements/find/batch",
        Some(json!({"statements": [{"statement": statement}]})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(json(&r)["items"][0]["answer"].is_string(), "{}", r.body);
    let res = tool(
        &a,
        "find_statements",
        json!({"statements": [{"statement": statement}]}),
        ip,
    )
    .await;
    assert!(
        res["structuredContent"]["items"][0]["answer"].is_string(),
        "{res}"
    );
    db.drop().await;
}

/// `POST /api/v1/statements/find` takes `fields` as the batch bodies do, a repeated `fields`
/// parameter says to send one list, and a miss with a long name suggests a search QED takes
/// (review round 2, R2-3, R2-8, R2-4).
#[tokio::test]
async fn fields_forms_and_long_misses_answer_what_works() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let ip = "10.7.0.14";
    let r = send(
        &a,
        "POST",
        "/api/v1/statements/find",
        Some(json!({"statement": "theorem t : 2 ^ 10 = 1024", "fields": ["name", "project"]})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        keys(&json(&r)["exact"][0]),
        set(&[
            "name",
            "project",
            "match",
            "status",
            "checked_at",
            "polarity"
        ])
    );
    let r = send(
        &a,
        "GET",
        "/api/v1/statements/find?statement=theorem+t+%3A+2+%5E+10+%3D+1024&fields=name",
        None,
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = send(
        &a,
        "GET",
        "/api/v1/theorems/mathlib/Nat.Prime.two_le?fields=name&fields=slug",
        None,
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(
        json(&r)["error"]["next"]
            .as_str()
            .unwrap_or("")
            .starts_with("Send each parameter once."),
        "{}",
        r.body
    );

    // An 803-character name: the near-name search and the suggested one use its last parts.
    let name = format!("{}bar", "Foo.".repeat(200));
    let r = send(
        &a,
        "GET",
        &format!("/api/v1/theorems/mathlib/{name}"),
        None,
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    let next = json(&r)["error"]["next"].as_str().unwrap_or("").to_string();
    let q = next
        .split("q=")
        .nth(1)
        .and_then(|rest| rest.split(". ").next())
        .expect("a search in next");
    let suggested = percent_encoding::percent_decode_str(q)
        .decode_utf8_lossy()
        .to_string();
    assert!(suggested.chars().count() <= 300, "{suggested}");
    assert!(suggested.ends_with("Foo.bar"), "{suggested}");
    let r = send(&a, "GET", &format!("/api/v1/theorems?q={q}"), None, ip).await;
    assert_eq!(r.status, StatusCode::OK, "the suggested search: {}", r.body);
    let res = tool(
        &a,
        "get_theorems",
        json!({"theorems": [{"project": "mathlib", "name": name}]}),
        ip,
    )
    .await;
    let mcp_next = res["structuredContent"]["items"][0]["error"]["next"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let query = mcp_next.split('"').nth(1).expect("a query in next");
    assert_eq!(query, suggested, "{mcp_next}");
    db.drop().await;
}

/// Over MCP an input error names the tool to call, and the public pages date the change and take
/// the always-sent fields from the marks (review round 2, R2-5, R2-6, R2-7, R2-9).
#[tokio::test]
async fn mcp_errors_and_pages_say_what_holds() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let ip = "10.7.0.15";
    let res = tool(
        &a,
        "get_theorems",
        json!({"theorems": [{"project": "m".repeat(201), "name": "x"}]}),
        ip,
    )
    .await;
    assert_eq!(
        res["structuredContent"]["items"][0]["error"]["next"],
        "Call list_projects for every project's slug."
    );
    let res = tool(
        &a,
        "list_project_theorems",
        json!({"project": "math\u{0}lib"}),
        ip,
    )
    .await;
    assert!(
        res["structuredContent"]["error"]["next"]
            .as_str()
            .unwrap_or("")
            .ends_with("Call list_projects for every project's slug."),
        "{res}"
    );
    let res = tool(&a, "search_theorems", json!({"query": "a\u{0}b"}), ip).await;
    assert!(
        res["structuredContent"]["error"]["next"]
            .as_str()
            .unwrap_or("")
            .contains("call find_statement"),
        "{res}"
    );
    let always = r::TheoremItem::shape().always.clone();
    for page in ["/api", "/api.md", "/mcp", "/mcp.md"] {
        let r = a.get(page).await;
        assert_eq!(r.status, StatusCode::OK, "{page}");
        assert!(
            !r.body.contains("issue #"),
            "{page} dates the change by an issue"
        );
        if page.starts_with("/api") {
            for f in &always {
                assert!(r.body.contains(f.as_str()), "{page} does not name {f}");
            }
        }
    }
    let init = json(
        &send(
            &a,
            "POST",
            "/mcp",
            Some(
                json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "t", "version": "1"}}}),
            ),
            ip,
        )
        .await,
    );
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap_or("")
            .contains("every theorem record and list item carries polarity"),
        "{init}"
    );
    db.drop().await;
}

/// Review round 3: the MCP transport's size limit, unknown body keys, array `fields` and a long
/// statement in an MCP batch each answer a clear error of their own.
#[tokio::test]
async fn round_three_edges_answer_clear_errors() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let ip = "10.7.0.16";
    // R3-1: 50 statements of 21,212 bytes fit the schema and pass 1 MB; the answer is the JSON
    // error every other refusal gets.
    let statement = format!("theorem t : {}", "∀ n : ℕ, n ≤ n → ".repeat(848));
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "find_statements",
        "arguments": {"statements": vec![json!({"statement": statement}); 50]}}});
    assert!(body.to_string().len() > 1 << 20);
    let r = send(&a, "POST", "/mcp", Some(body), ip).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{:.300}", r.body);
    let e = &json(&r)["error"];
    assert_eq!(e["code"], "bad_request");
    assert_eq!(
        e["message"],
        "The request is larger than 1 MB, the most QED's MCP server reads."
    );
    assert!(
        e["next"].as_str().unwrap_or("").contains("smaller calls"),
        "{e}"
    );

    // R3-2: an unknown key of 500 kB is named, cut short.
    let mut batch =
        json!({"theorems": [{"project": "mathlib", "name": "Nat.exists_infinite_primes"}]});
    batch["k".repeat(500_000)] = json!(1);
    let r = send(&a, "POST", "/api/v1/theorems/batch", Some(batch), ip).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.len() < 2_000, "an error of {} bytes", r.body.len());
    assert!(r.body.contains("unknown field"), "{:.300}", r.body);

    // R3-6: an array names each field once, without commas; an empty one keeps only what every
    // answer keeps.
    let one = json!([{"project": "mathlib", "name": "Nat.exists_infinite_primes"}]);
    // The count comes from the record's type, so a field added later changes it with no edit here.
    let count = r::TheoremRecord::shape().fields.len();
    for (fields, says) in [
        (
            json!(["name,slug"]),
            "The name name,slug in fields holds a comma.".to_string(),
        ),
        (
            json!(vec!["statement"; 120]),
            format!("fields names 120 fields; a theorem has {count}."),
        ),
    ] {
        let r = send(
            &a,
            "POST",
            "/api/v1/theorems/batch",
            Some(json!({"theorems": one, "fields": fields})),
            ip,
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
        assert_eq!(json(&r)["error"]["message"], says);
    }
    let r = send(
        &a,
        "POST",
        "/api/v1/theorems/batch",
        Some(json!({"theorems": one, "fields": []})),
        ip,
    )
    .await;
    assert_eq!(
        keys(&json(&r)["items"][0]),
        set(&["status", "checked_at", "polarity"])
    );

    // R3-7: a statement over 20,000 characters is its own item's error over MCP, as over REST.
    let long = format!("theorem t : {}", "x".repeat(20_005));
    let asked = json!([{"statement": "theorem t : 2 ^ 10 = 1024"}, {"statement": long}]);
    let res = tool(&a, "find_statements", json!({"statements": asked}), ip).await;
    assert_ne!(res["isError"], true, "{:.300}", res.to_string());
    let items = res["structuredContent"]["items"].clone();
    assert!(items[0]["answer"].is_string());
    assert_eq!(
        items[1]["error"]["message"],
        "The statement is longer than 20,000 characters."
    );
    let r = send(
        &a,
        "POST",
        "/api/v1/statements/find/batch",
        Some(json!({"statements": asked})),
        ip,
    )
    .await;
    assert_eq!(json(&r)["items"][1]["error"], items[1]["error"]);

    // R3-3: a name of three-byte characters two edits from a field is still suggested.
    let r = send(
        &a,
        "GET",
        "/api/v1/theorems?q=prime&fields=s%E2%86%92a%E2%86%92us",
        None,
        ip,
    )
    .await;
    assert_eq!(json(&r)["error"]["did_you_mean"], json!(["status"]));
    db.drop().await;
}

/// A `POST` reads only its body: a query parameter is refused, not ignored, and so is a body key
/// the endpoint does not have (review round 4, R4-1); the refusal says where the parameter goes
/// (R4-5).
#[tokio::test]
async fn a_post_reads_only_its_body() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let ip = "10.7.0.17";
    let statement = json!({"statement": "theorem t : 2 ^ 10 = 1024"});
    let r = send(
        &a,
        "POST",
        "/api/v1/statements/find?fields=name&limit=1",
        Some(statement.clone()),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(json(&r)["error"]["message"], "Unknown parameter fields.");
    // The next step says where the parameter goes (R4-5).
    assert_eq!(
        json(&r)["error"]["next"],
        "Put fields in the JSON body, as a comma-separated string or an array of names. POST /api/v1/statements/find reads only its JSON body, which takes fields, limit, statement, statement_sha256 and type_sha256."
    );
    for (path, sent, next) in [
        (
            "/api/v1/theorems/batch?fields=name",
            json!({"theorems": [{"project": "mathlib", "name": "Nat.exists_infinite_primes"}]}),
            "Put fields in the JSON body, as a comma-separated string or an array of names. POST /api/v1/theorems/batch reads only its JSON body, which takes fields and theorems.",
        ),
        (
            "/api/v1/statements/find/batch?limit=1",
            json!({"statements": [{"statement": "theorem t : 2 ^ 10 = 1024"}]}),
            "Put limit in the JSON body. POST /api/v1/statements/find/batch reads only its JSON body, which takes fields, limit and statements.",
        ),
        (
            "/api/v1/submissions?nope=1",
            json!({}),
            "POST /api/v1/submissions reads only its JSON body, which takes commit, kind and repository.",
        ),
    ] {
        let r = send(&a, "POST", path, Some(sent), ip).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{path}: {}", r.body);
        assert_eq!(json(&r)["error"]["next"], next, "{path}");
    }
    let r = send(
        &a,
        "POST",
        "/api/v1/statements/find",
        Some(json!({"statement": "theorem t : 2 ^ 10 = 1024", "feilds": "name"})),
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let e = &json(&r)["error"];
    assert!(
        e["message"]
            .as_str()
            .unwrap_or("")
            .contains("unknown field"),
        "{e}"
    );
    // A method the route does not take answers 405 first, whatever the query holds (review
    // round 1 of issue #32, R1-3).
    for (method, path) in [
        ("POST", "/api/v1/projects?fields=name"),
        ("POST", "/api/v1/projects/mathlib/builds/fc4f59e5?limit=1"),
        ("POST", "/api/v1/projects?nope=1"),
        ("DELETE", "/api/v1/projects?fields=name"),
        ("GET", "/api/v1/theorems/batch?fields=name"),
    ] {
        let r = send(&a, method, path, Some(json!({})), ip).await;
        assert_eq!(
            r.status,
            StatusCode::METHOD_NOT_ALLOWED,
            "{method} {path}: {}",
            r.body
        );
        let e = &json(&r)["error"];
        assert_eq!(e["code"], "method_not_allowed");
        assert!(e["next"].as_str().unwrap_or("").starts_with("Send "), "{e}");
    }
    // The same query parameters still work on the GET form, and the body without the typo.
    let r = send(
        &a,
        "GET",
        "/api/v1/statements/find?statement=theorem+t+:+2+%5E+10+%3D+1024&fields=name&limit=1",
        None,
        ip,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = send(&a, "POST", "/api/v1/statements/find", Some(statement), ip).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    db.drop().await;
}

/// An optional argument whose schema allows null takes null as "left out", whatever its list of
/// values: a client that fills optional arguments with null, as their type invites, is answered
/// (review round 4, R4-6).
#[tokio::test]
async fn null_is_an_optional_argument_left_out() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    // Every nullable argument with a list of values lists null.
    for t in qed_web::mcp::tools() {
        let props = t.input_schema.get("properties").and_then(|p| p.as_object());
        for (name, s) in props.into_iter().flatten() {
            let nullable = s["type"]
                .as_array()
                .is_some_and(|ts| ts.iter().any(|x| x == "null"));
            if let Some(values) = s["enum"].as_array().filter(|_| nullable) {
                assert!(
                    values.contains(&Value::Null),
                    "{}: {name} allows null and its enum does not",
                    t.name
                );
            }
        }
    }
    let a = app(&db.pool).await;
    let ip = "10.7.0.18";
    for (name, args) in [
        (
            "search_theorems",
            json!({"query": "prime", "detail": null, "sort": null, "status": null, "limit": null}),
        ),
        (
            "list_project_theorems",
            json!({"project": "mathlib", "detail": null, "sort": null, "status": null}),
        ),
        (
            "get_theorem",
            json!({"project": "mathlib", "name": "Nat.exists_infinite_primes", "detail": null}),
        ),
        (
            "get_build",
            json!({"project": "mathlib", "commit": "fc4f59e5", "detail": null, "cursor": null}),
        ),
        ("list_projects", json!({"detail": null})),
    ] {
        let res = tool(&a, name, args.clone(), ip).await;
        assert_ne!(res["isError"], true, "{name} {args}: {res}");
    }
    // A null detail is the tool's default: full for a single read, concise for a list.
    let full = tool(
        &a,
        "get_theorem",
        json!({"project": "mathlib", "name": "Nat.exists_infinite_primes", "detail": null}),
        ip,
    )
    .await;
    assert!(full["structuredContent"]["use"].is_object());
    let concise = tool(&a, "list_projects", json!({"detail": null}), ip).await;
    assert!(
        concise["structuredContent"]["items"][0]
            .get("repository")
            .is_none()
    );
    // A value outside the list is still refused.
    let res = tool(
        &a,
        "get_theorem",
        json!({"project": "mathlib", "name": "x", "detail": "brief"}),
        ip,
    )
    .await;
    assert_eq!(res["isError"], true);
    db.drop().await;
}
