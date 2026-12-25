//! The OpenAPI document and the MCP output schemas describe what QED sends. Every operation is
//! called on a seeded server and its answer is checked against the schema the document generates
//! for it, strictly: a field the API sends without describing it fails. The docs agents read name
//! every route and tool, and the examples in docs/api.md run and print what they say. Needs
//! `DATABASE_URL`; without it the test prints a note and passes.

mod common;

use std::collections::BTreeSet;
use std::net::SocketAddr;

use axum::http::StatusCode;
use common::*;
use qed_web::schema_check::{Mode, check};
use serde_json::{Value, json};

/// The operation of the document that answers `method path`, and the path template.
fn operation<'a>(doc: &'a Value, method: &str, path: &str) -> Option<(&'a Value, String)> {
    let path = path.split('?').next().unwrap_or(path);
    let got: Vec<&str> = path.split('/').collect();
    for (template, ops) in doc["paths"].as_object()? {
        let want: Vec<&str> = template.split('/').collect();
        let fits = want.len() == got.len()
            && want
                .iter()
                .zip(&got)
                .all(|(w, g)| w.starts_with('{') || w == g);
        // `{name}` and `{path}` take the rest of a theorem path, dots and slashes included.
        let rest = (template.ends_with("{name}") || template.ends_with("{path}"))
            && template.starts_with("/api/v1/theorems/")
            && got.len() >= want.len()
            && got[..want.len() - 1]
                .iter()
                .zip(&want)
                .all(|(g, w)| w.starts_with('{') || w == g);
        if (fits || rest)
            && let Some(op) = ops.get(method)
        {
            return Some((op, template.clone()));
        }
    }
    None
}

fn violations(doc: &Value, method: &str, path: &str, status: u16, body: &str) -> Vec<String> {
    let Some((op, template)) = operation(doc, method, path) else {
        return vec![format!("{method} {path}: not in the document")];
    };
    let Some(resp) = op["responses"].get(status.to_string()) else {
        return vec![format!(
            "{method} {template}: status {status} is not documented"
        )];
    };
    let Some(schema) = resp["content"]["application/json"].get("schema") else {
        return vec![];
    };
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return vec![format!(
            "{method} {path}: the body is not JSON: {body:.200}"
        )];
    };
    check(&v, schema, doc, Mode::Strict)
        .into_iter()
        .map(|x| format!("{method} {path} ({status}): {}", x.message))
        .collect()
}

/// Descriptions of reuse distinguish the prior accepted build from any checks the current
/// run might skip.
#[test]
fn reuse_descriptions_do_not_claim_that_later_checks_ran() {
    let doc = qed_web::openapi::document("https://qedsquare.com");
    let schemas = &doc["components"]["schemas"];
    for description in [
        &schemas["Step"]["properties"]["reused_from"]["description"],
        &schemas["TheoremRecord"]["properties"]["reused_modules"]["description"],
        &schemas["ModuleRecord"]["description"],
    ] {
        assert!(
            description
                .as_str()
                .is_some_and(|s| s.contains("if they run")),
            "{description}"
        );
    }
    for docs in [
        include_str!("../../../docs/api.md"),
        include_str!("../../../skill/qed/SKILL.md"),
    ] {
        assert!(docs.contains("if they run"));
    }
}

/// Two library images' replays for the status: one sealed under its current key with an older key
/// before it, one with roots that have not passed, a fault with its reason and a running root.
async fn library_replays(pool: &sqlx::PgPool) {
    let rows = [
        ("a", "1", "Mathlib.Data", "pass", None, 600),
        ("a", "2", "Mathlib.Data", "pass", None, 60),
        ("a", "2", "Mathlib.Order", "pass", None, 50),
        (
            "b",
            "3",
            "FormalConjectures.ErdosProblems.«1»..FormalConjectures.ErdosProblems.«99»",
            "fault",
            Some("kernel:qed-lean4lean: time limit: the step did not finish within 1800s"),
            40,
        ),
        ("b", "3", "=Mathlib", "pass", None, 30),
        ("b", "3", "Mathlib.Topology", "running", None, 5),
    ];
    for (image, kernels, root, state, reason, mins) in rows {
        let ended = matches!(state, "pass" | "fail" | "fault");
        sqlx::query(
            "insert into library_replays
                (image_sha256, kernels_sha256, root, modules_sha256, environment_id,
                 kernel_profile, modules, mode, state, attempts, run_id, worker, lease_expires_at,
                 reason, record_sha256, record, started_at, finished_at, updated_at)
             values (repeat($1, 64), repeat($2, 64), $3, encode(sha256(convert_to($3, 'UTF8')), 'hex'),
                     'v4.33.1-0df444a3', 'v4.33-module-replay+v4.36-advisory', array[$3],
                     'per-module', $4, 1, gen_random_uuid(),
                     case when $6 then null else 'qed-worker-0' end,
                     case when $6 then null else now() + interval '10 minutes' end,
                     $5, case when $6 then repeat('c', 64) end, case when $6 then '{}'::jsonb end,
                     now() - make_interval(mins => $7),
                     case when $6 then now() - make_interval(mins => $7 - 1) end,
                     now() - make_interval(mins => $7 - 1))",
        )
        .bind(image)
        .bind(kernels)
        .bind(root)
        .bind(state)
        .bind(reason)
        .bind(ended)
        .bind(mins)
        .execute(pool)
        .await
        .expect("insert a library replay row");
    }
    sqlx::query(
        "insert into library_replay_sets
            (sha256, image_sha256, kernels_sha256, modules_sha256, environment_id, set)
         values (repeat('e', 64), repeat('a', 64), repeat('2', 64), repeat('d', 64),
                 'v4.33.1-0df444a3', '{}')",
    )
    .execute(pool)
    .await
    .expect("insert a library replay set");
    // The fault's record with its steps, its split into halves, and the worker's plan with a
    // stuck root, so that the evidence and the plan are checked against their schemas too.
    let record = serde_json::json!({
    "schema": "qed.library-replay/v3", "attempt": 1, "mode": "shared",
    "memory_bytes": 10u64 << 30,
    "modules": ["FormalConjectures.ErdosProblems.«1»", "FormalConjectures.ErdosProblems.«99»"],
    "targets": ["FormalConjectures.ErdosProblems.«1»", "FormalConjectures.ErdosProblems.«99»"],
    "steps": [
        {"name": "check:modules", "verdict": "ok", "exit_code": 0, "wall_ms": 9000,
         "peak_memory_bytes": 0, "outputs": {}},
        {"name": "kernel:qed-lean4lean", "verdict": "fault", "exit_code": 137, "signal": 9,
         "wall_ms": 300000, "peak_memory_bytes": 0, "reason": "out of memory",
         "outputs": {"module_replay_mode": "shared", "out_of_memory_limit_bytes": 10u64 << 30,
            "kubernetes_timing": {"attempts": [{"memory_limit_bytes": 10u64 << 30,
                "job_exit_code": 137, "job_signal": 9, "job_out_of_memory": true,
                "job_timed_out": false, "container_wall_ms": 290000}]}}}
    ]});
    sqlx::query(
        "update library_replays set record = $1
          where image_sha256 = repeat('b', 64) and state = 'fault'",
    )
    .bind(&record)
    .execute(pool)
    .await
    .expect("give the fault its record");
    sqlx::query(
        "insert into library_replay_splits
            (image_sha256, kernels_sha256, root, modules_sha256, reason)
         select image_sha256, kernels_sha256, root, modules_sha256, 'ran out of memory'
           from library_replays where image_sha256 = repeat('b', 64) and state = 'fault'",
    )
    .execute(pool)
    .await
    .expect("split the fault");
    sqlx::query(
        "insert into library_replay_plans
            (image_sha256, kernels_sha256, environment_id, mode, modules_per_root, runs,
             memory_bytes, modules, roots, split, left_roots, stuck, state, started_at,
             progress_at)
         values (repeat('b', 64), repeat('3', 64), 'v4.33.1-0df444a3', 'shared', 64, 2,
                 array[10737418240, 17179869184, 21474836480]::bigint[], 200, 201, 1, 3,
                 $1, 'stuck', now() - interval '40 minutes', now() - interval '29 minutes')",
    )
    .bind(serde_json::json!([{
        "root": "FormalConjectures.ErdosProblems.«231»", "modules_sha256": "f".repeat(64),
        "why": "faulted on each of its 3 attempts, the last with 20480 MiB; its one module \
                cannot be split",
    }]))
    .execute(pool)
    .await
    .expect("write the replay's plan");
}

#[tokio::test]
async fn answers_match_the_generated_schemas() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let doc: Value =
        serde_json::from_str(&a.get("/api/openapi.json").await.body).expect("openapi json");
    assert_eq!(doc["openapi"], "3.1.0");

    let vid: String = sqlx::query_scalar(
        "select v.id::text from verifications v join log_entries l on l.verification_id = v.id
         where v.visibility = 'public' order by l.seq limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a logged verification");
    let pair_vid: Option<String> = sqlx::query_scalar(
        "select v.id::text from verifications v join candidates c on c.id = v.candidate_id
         where v.visibility = 'public' and c.payload ? 'files' limit 1",
    )
    .fetch_optional(&db.pool)
    .await
    .expect("query");
    let theorem: String = sqlx::query_scalar(
        "select slug from theorems where status = 'conditional' and visibility = 'public' limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a conditional theorem");
    let unlisted: String = sqlx::query_scalar(
        "select slug from theorems where status not in ('verified', 'conditional') limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("an unlisted theorem");

    let (module_key, module_source): (String, String) =
        sqlx::query_as("select key, source_sha256 from module_records limit 1")
            .fetch_one(&db.pool)
            .await
            .expect("a seeded module record");
    library_replays(&db.pool).await;
    let status: Value =
        serde_json::from_str(&a.get("/api/v1/status").await.body).expect("status json");
    assert!(
        status["queue"]["verify"]["interactive"]["ready"].is_i64(),
        "{status}"
    );
    assert!(status["indexnow"]["queued"].is_i64(), "{status}");
    assert!(status["indexnow"]["enabled"].is_boolean(), "{status}");
    assert!(
        status["indexnow"]["oldest_queued_seconds"].is_i64(),
        "{status}"
    );
    assert_eq!(
        status["library_replays"].as_array().map(Vec::len),
        Some(2),
        "the status shows both replays, so their schema is checked: {status}"
    );
    let unsealed = status["library_replays"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["current"]["plan"].is_object()))
        .expect("the replay with a plan");
    assert_eq!(unsealed["current"]["plan"]["stuck_count"], 1, "{status}");
    assert!(
        unsealed["current"]["not_passed"]
            .as_array()
            .is_some_and(|roots| roots
                .iter()
                .any(|r| r["evidence"]["steps"][1]["resource"] == "memory" && r["split"] == true)),
        "the fault shows its evidence and its split, so their schema is checked: {status}"
    );
    // An account with a token, for the profile and the feed.
    let token = format!("qed_{}", "c".repeat(64));
    qed_core::db::native::issue_token(&db.pool, "alice", &qed_core::sha256_hex(token.as_bytes()))
        .await
        .expect("a token");
    let get = |p: &str| ("GET", p.to_string(), None::<String>);
    let post = |p: &str, b: Value| ("POST", p.to_string(), Some(b.to_string()));
    let mut calls = vec![
        get("/api/v1/theorems"),
        get("/api/v1/theorems?q=prime"),
        get("/api/v1/native/search?q=proof"),
        get("/api/v1/theorems?q=Nat.Prime&limit=3"),
        get("/api/v1/theorems?sort=last_verified"),
        get("/api/v1/theorems?limit=500"),
        get("/api/v1/theorems?nope=1"),
        get("/api/v1/theorems/mathlib/Nat.exists_infinite_primes"),
        get(&format!("/api/v1/theorems/{theorem}")),
        get(&format!("/api/v1/theorems/{unlisted}")),
        get("/api/v1/theorems/mathlib/Nat.no_such"),
        get("/api/v1/theorems/by-path/leanprover-community/mathlib4/Nat.exists_infinite_primes"),
        get("/api/v1/theorems/by-path/leanprover-community/mathlib4/Nat.no_such"),
        get("/api/v1/theorems/by-path/leanprover-community/mathlib4"),
        get("/api/v1/theorems/by-path/nobody/nothing/X"),
        get(&format!("/api/v1/verifications/{vid}")),
        get("/api/v1/verifications/not-a-uuid"),
        get(&format!("/api/v1/verifications/{vid}/files/no-such")),
        get("/api/v1/log/head"),
        get("/api/v1/log/entries"),
        get("/api/v1/log/entries?after=1&limit=2"),
        get("/api/v1/log/entries?limit=5000"),
        get("/api/v1/log/entries/1"),
        get("/api/v1/log/entries/999999"),
        get("/api/v1/fields"),
        get("/api/v1/toolchains"),
        get("/api/v1/suggest?q=quadratic%20re"),
        get("/api/v1/suggest?q=Nat.Prime.tw"),
        get("/api/v1/suggest?q=theorem+t+:+1+%2B+1+%3D+2"),
        get("/api/v1/suggest?nope=1"),
        get("/api/v1/accounts/leanprover-community"),
        get("/api/v1/accounts/@LeanProver-Community"),
        get("/api/v1/accounts/alice"),
        get("/api/v1/accounts/nobody-here"),
        get("/api/v1/feed"),
        get("/api/v1/feed?tab=all"),
        get("/api/v1/feed?tab=following"),
        get("/api/v1/feed?tab=x"),
        get("/api/v1/feed?tab=all&after=not-a-cursor"),
        get("/api/v1/feed?nope=1"),
        get("/api/v1/theorems?q=quadratc%20reciprocity"),
        get("/api/v1/theorems?q=prime&as_typed=true"),
        get("/api/v1/statements/find?statement=theorem+t+(n+:+%E2%84%95)+:+n+%2B+0+%3D+n"),
        get("/api/v1/statements/find?statement=hello"),
        get("/api/v1/statements/find?statement=theorem+t+:+True&limit=500"),
        post(
            "/api/v1/statements/find",
            json!({"statement": "theorem t (p : ℕ) (hp : p.Prime) : 2 ≤ p"}),
        ),
        post("/api/v1/statements/find", json!({})),
        get(&format!("/api/v1/modules/{module_key}")),
        get("/api/v1/modules/not-a-key"),
        get(&format!("/api/v1/modules/{}", "0".repeat(64))),
        get(&format!("/api/v1/modules/{module_key}/compiled")),
        get(&format!(
            "/api/v1/packages/resolve?repository=github.com%2Fexample%2Fbase&commit={}&toolchain_manifest_sha256={}",
            "a".repeat(40),
            "b".repeat(64)
        )),
        get(&format!(
            "/api/v1/packages/{}/{}/objects/manifest",
            "a".repeat(64),
            "b".repeat(64)
        )),
        get(&format!(
            "/api/v1/packages/{}/{}/lake/revisions/base/{}.jsonl",
            "a".repeat(64),
            "b".repeat(64),
            "c".repeat(40)
        )),
        get(&format!(
            "/api/v1/packages/{}/{}/lake/artifacts/base/{}.art",
            "a".repeat(64),
            "b".repeat(64),
            "c".repeat(16)
        )),
        get("/api/v1/packages/resolve?repository=example&wrong=1"),
        post(
            "/api/v1/modules/find",
            json!({"environment": "v4.33.1-0df444a3", "module": "OMAStatements.Fixture", "source_sha256": module_source}),
        ),
        post(
            "/api/v1/modules/find",
            json!({"environment": "v4.33.1-0df444a3", "module": "OMAStatements.Fixture", "source_sha256": "1".repeat(64), "lean_sha256": "2".repeat(64)}),
        ),
        post("/api/v1/modules/find", json!({"environment": "x"})),
        post("/api/v1/witness-runs", json!({"nonsense": true})),
        get("/api/v1/status"),
        get("/api/v1/version"),
    ];
    if let Some(p) = &pair_vid {
        calls.push(get(&format!("/api/v1/verifications/{p}")));
    }
    let mut problems = Vec::new();
    let mut answered: BTreeSet<(String, String)> = BTreeSet::new();
    for (method, path, body) in &calls {
        let headers: Vec<(&str, &str)> = vec![("content-type", "application/json")];
        let r = a.req(method, path, &headers, body.as_deref()).await;
        let status = r.status.as_u16();
        assert!(status != 500, "{method} {path} answered 500: {}", r.body);
        problems.extend(violations(
            &doc,
            &method.to_lowercase(),
            path,
            status,
            &r.body,
        ));
        if let Some((op, t)) = operation(&doc, &method.to_lowercase(), path)
            && (r.status.is_success() || (r.status == StatusCode::GONE && op["deprecated"] == true))
        {
            answered.insert((method.to_lowercase(), t));
        }
    }
    assert!(
        problems.is_empty(),
        "answers that do not fit the document:\n{}",
        problems.join("\n")
    );

    // Each operation has a successful answer or its documented retirement response, except
    // those that need data the fixtures do not have.
    let needs_data: BTreeSet<(String, String)> = [
        ("get", "/api/v1/verifications/{id}/steps/{n}/log"),
        ("get", "/api/v1/verifications/{id}/files/{name}"),
        // The seeded module's file is in no blob store.
        ("get", "/api/v1/modules/{key}/compiled"),
        ("post", "/api/v1/witness-runs"),
        ("post", "/api/v1/verification-batches"),
        ("get", "/api/v1/verification-batches/{id}"),
        ("post", "/api/v1/verification-batches/{id}/publish"),
        ("post", "/api/v1/verification-batches/{id}/withdraw"),
        (
            "get",
            "/api/v1/verification-batches/{id}/items/{item}/verification",
        ),
        // Checks of submitted exports need a token and QED_EXPORT_CHECKS: tests/check_intake.rs
        // calls each and compares its answers with these schemas.
        ("put", "/api/v1/exports/{sha256}"),
        ("get", "/api/v1/exports/{sha256}"),
        ("post", "/api/v1/checks"),
        ("get", "/api/v1/checks"),
        ("get", "/api/v1/checks/{id}"),
        ("get", "/api/v1/checks/{id}/verification"),
        ("get", "/api/v1/checks/{id}/events"),
        ("post", "/api/v1/native/projects/{project}/drafts"),
        ("get", "/api/v1/native/drafts/{id}"),
        ("get", "/api/v1/native/drafts/{id}/events"),
        ("get", "/api/v1/native/drafts/{id}/runs/{run}"),
        ("post", "/api/v1/native/drafts/{id}/publish"),
        ("get", "/api/v1/native/releases/{id}"),
        ("get", "/api/v1/native/releases/{id}/theorems/{name}"),
        // Need a token: the test calls them below.
        ("put", "/api/v1/account/profile"),
        ("get", "/api/v1/account/limits"),
        ("get", "/api/v1/packages/resolve"),
        (
            "get",
            "/api/v1/packages/{manifest}/{transport}/objects/{kind}",
        ),
        (
            "get",
            "/api/v1/packages/{manifest}/{transport}/lake/revisions/{scope}/{file}",
        ),
        (
            "get",
            "/api/v1/packages/{manifest}/{transport}/lake/artifacts/{scope}/{file}",
        ),
    ]
    .iter()
    .map(|(m, p)| (m.to_string(), p.to_string()))
    .collect();
    for (m, p) in qed_web::openapi::PATHS {
        let k = (m.to_string(), p.to_string());
        assert!(
            answered.contains(&k) || needs_data.contains(&k),
            "{m} {p} is documented but no call in this test answered it"
        );
    }

    // Profiles and the feed.
    let owner: Value =
        serde_json::from_str(&a.get("/api/v1/accounts/leanprover-community").await.body)
            .expect("json");
    assert_eq!(owner["kind"], "github_owner");
    assert_eq!(owner["claimed"], false);
    assert_eq!(owner["handle"], "leanprover-community");
    assert_eq!(
        owner["canonical_url"],
        "https://qedsquare.com/leanprover-community"
    );
    assert!(owner["verified"].as_i64().unwrap_or(0) > 0, "{owner}");
    let missing = a.get("/api/v1/accounts/nobody-here").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert!(missing.body.contains("\"next\""), "{}", missing.body);
    assert!(
        missing
            .body
            .contains("QED has no profile called nobody-here")
            && missing.body.contains("search_theorems"),
        "the API's own 404 text: {}",
        missing.body
    );
    assert_eq!(owner["claimed_by"], Value::Null);
    assert_eq!(owner["joined"], Value::Null);
    let empty_tab = a.get("/api/v1/feed?tab=").await;
    assert_eq!(empty_tab.status, StatusCode::OK, "{}", empty_tab.body);
    let bad_tab = a.get("/api/v1/feed?tab=x").await;
    assert_eq!(bad_tab.status, StatusCode::BAD_REQUEST);
    assert!(
        bad_tab.body.contains("following, tab=all, tab=you"),
        "{}",
        bad_tab.body
    );
    let bad_cursor = a.get("/api/v1/feed?after=zzz").await;
    assert_eq!(bad_cursor.status, StatusCode::BAD_REQUEST);
    for tab in ["following", "you"] {
        let r = a.get(&format!("/api/v1/feed?tab={tab}")).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{tab}");
        assert!(r.body.contains("authentication_required"), "{}", r.body);
        assert!(r.body.contains("Authorization header"), "{}", r.body);
    }
    let all: Value = serde_json::from_str(&a.get("/api/v1/feed?tab=all").await.body).expect("json");
    assert!(
        !all["events"].as_array().expect("events").is_empty(),
        "{all}"
    );
    if let Some(next) = all["next_cursor"].as_str() {
        let page2 = a.get(&format!("/api/v1/feed?tab=all&after={next}")).await;
        assert_eq!(page2.status, StatusCode::OK, "{}", page2.body);
        let v: Value = serde_json::from_str(&page2.body).expect("json");
        assert_ne!(v["events"][0]["at"], Value::Null, "{v}");
    }
    let auth = format!("Bearer {token}");
    let headers = [
        ("content-type", "application/json"),
        ("authorization", auth.as_str()),
    ];
    for tab in ["following", "you"] {
        let r = a
            .req("GET", &format!("/api/v1/feed?tab={tab}"), &headers, None)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{tab}: {}", r.body);
        let problems = violations(&doc, "get", "/api/v1/feed", 200, &r.body);
        assert!(problems.is_empty(), "{problems:?}");
    }
    let put = |body: Value| {
        let (a, headers) = (&a, headers);
        async move {
            a.req(
                "PUT",
                "/api/v1/account/profile",
                &headers,
                Some(&body.to_string()),
            )
            .await
        }
    };
    let limits = a.req("GET", "/api/v1/account/limits", &headers, None).await;
    assert_eq!(limits.status, StatusCode::OK, "{}", limits.body);
    let problems = violations(&doc, "get", "/api/v1/account/limits", 200, &limits.body);
    assert!(problems.is_empty(), "{problems:?}");
    let anon = a.req("GET", "/api/v1/account/limits", &[], None).await;
    assert_eq!(anon.status, StatusCode::UNAUTHORIZED);
    let problems = violations(&doc, "get", "/api/v1/account/limits", 401, &anon.body);
    assert!(problems.is_empty(), "{problems:?}");
    let saved = put(json!({"biography": "Proves things.", "affiliation": "A university", "location": "", "website": "https://example.org", "orcid": "0000-0002-1825-0097"})).await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    let problems = violations(&doc, "put", "/api/v1/account/profile", 200, &saved.body);
    assert!(problems.is_empty(), "{problems:?}");
    let mine: Value =
        serde_json::from_str(&a.get("/api/v1/accounts/alice").await.body).expect("json");
    assert_eq!(mine["kind"], "account");
    assert_eq!(mine["biography"], "Proves things.");
    assert_eq!(mine["location"], Value::Null);
    assert_eq!(mine["orcid"], "0000-0002-1825-0097");
    assert_eq!(mine["canonical_url"], "https://qedsquare.com/alice");
    assert_eq!(mine["claimed_by"], Value::Null);
    assert!(
        mine["joined"]
            .as_str()
            .is_some_and(|j| j.ends_with('Z') || j.contains('+')),
        "{mine}"
    );
    for (body, field) in [
        (
            json!({"biography": "x".repeat(161), "affiliation": "", "location": "", "website": "", "orcid": ""}),
            "biography",
        ),
        (
            json!({"biography": "", "affiliation": "", "location": "", "website": "http://example.org", "orcid": ""}),
            "website",
        ),
        (
            json!({"biography": "", "affiliation": "", "location": "", "website": "", "orcid": "0000-0002-1825-0098"}),
            "orcid",
        ),
    ] {
        let r = put(body).await;
        assert_eq!(
            r.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{field}: {}",
            r.body
        );
        let problems = violations(&doc, "put", "/api/v1/account/profile", 422, &r.body);
        assert!(problems.is_empty(), "{field}: {problems:?}");
        assert!(
            r.body.contains(&format!("\"field\":\"{field}\"")),
            "{}",
            r.body
        );
    }
    let anon = a
        .req(
            "PUT",
            "/api/v1/account/profile",
            &[("content-type", "application/json")],
            Some("{}"),
        )
        .await;
    assert_eq!(anon.status, StatusCode::UNAUTHORIZED);
    let still: Value =
        serde_json::from_str(&a.get("/api/v1/accounts/alice").await.body).expect("json");
    assert_eq!(
        still["biography"], "Proves things.",
        "a refused edit changes nothing"
    );

    // A claimed GitHub owner stays a github_owner and names the account that claimed it.
    let alice = qed_core::db::signin::profile(&db.pool, "alice")
        .await
        .expect("profile")
        .expect("alice");
    qed_core::db::signin::claim(&db.pool, alice.id, "leanprover-community", "42")
        .await
        .expect("claim");
    let claimed = a.get("/api/v1/accounts/leanprover-community").await;
    assert_eq!(claimed.status, StatusCode::OK, "{}", claimed.body);
    let problems = violations(
        &doc,
        "get",
        "/api/v1/accounts/leanprover-community",
        200,
        &claimed.body,
    );
    assert!(problems.is_empty(), "{problems:?}");
    let claimed: Value = serde_json::from_str(&claimed.body).expect("json");
    assert_eq!(claimed["kind"], "github_owner", "{claimed}");
    assert_eq!(claimed["claimed"], true);
    assert_eq!(claimed["claimed_by"], "alice");

    // Project slugs are found in any letter case, and a near miss is named (AGT-14).
    let r = a
        .get("/api/v1/theorems/MATHLIB/Nat.exists_infinite_primes")
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("\"project\":\"mathlib\""));
    let r = a
        .get("/api/v1/theorems/mathlb/Nat.exists_infinite_primes")
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.body.contains("did_you_mean"), "{}", r.body);

    // A run's files: what a witness needs, as JSON.
    let r = a.get(&format!("/api/v1/verifications/{vid}")).await;
    let v: Value = serde_json::from_str(&r.body).expect("json");
    for f in v["files"].as_array().expect("files") {
        let url = f["url"]
            .as_str()
            .expect("url")
            .replace("https://qedsquare.com", "");
        let r = a.get(&url).await;
        assert_eq!(r.status, StatusCode::OK, "{url}");
        if url.ends_with(".json") {
            let _: Value = serde_json::from_str(&r.body).expect("a run file in JSON");
        }
    }

    // MCP: every tool's answer fits its outputSchema, strictly.
    let mcp = |body: String| {
        let a = &a;
        async move {
            a.req(
                "POST",
                "/mcp",
                &[
                    ("content-type", "application/json"),
                    ("accept", "application/json, text/event-stream"),
                    ("mcp-protocol-version", "2025-06-18"),
                ],
                Some(&body),
            )
            .await
        }
    };
    let list: Value = serde_json::from_str(
        &mcp(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.into())
            .await
            .body,
    )
    .expect("tools/list");
    let tools = list["result"]["tools"].as_array().expect("tools").clone();
    let (project, name) = theorem.split_once('/').expect("slug");
    let calls: Vec<(&str, Value)> = vec![
        ("search_theorems", json!({"query": "prime", "limit": 3})),
        ("search_native_proofs", json!({"q": "proof", "limit": 3})),
        (
            "find_statement",
            json!({"statement": "theorem t (p : ℕ) (hp : p.Prime) : 2 ≤ p"}),
        ),
        ("get_theorem", json!({"project": project, "name": name})),
        (
            "get_theorem",
            json!({"path": "/leanprover-community/mathlib4/Nat.exists_infinite_primes"}),
        ),
        ("get_theorem", json!({"project": project})),
        ("get_module", json!({"key": module_key})),
        (
            "resolve_package",
            json!({"repository":"github.com/example/base", "commit": "a".repeat(40), "toolchain_manifest_sha256": "b".repeat(64)}),
        ),
        (
            "find_module",
            json!({"environment": "v4.33.1-0df444a3", "module": "OMAStatements.Fixture", "source_sha256": module_source, "imports": []}),
        ),
        ("list_fields", json!({})),
        ("list_toolchains", json!({})),
        ("get_profile", json!({"handle": "leanprover-community"})),
        ("get_profile", json!({"handle": "alice"})),
        ("get_feed", json!({})),
        ("get_feed", json!({"tab": "all"})),
        ("get_feed", json!({"tab": "you"})),
        ("get_verification", json!({"id": vid})),
        (
            "get_step_log",
            json!({"id": vid, "step": 1, "max_lines": 5}),
        ),
        ("get_run_file", json!({"id": vid, "name": "spec.json"})),
        ("get_log_head", json!({})),
        ("get_log_entries", json!({"after": 0, "limit": 3})),
        ("push_native_draft", json!({})),
        ("get_native_draft", json!({})),
        ("get_native_run", json!({})),
        ("publish_native_draft", json!({})),
        (
            "get_native_release",
            json!({"id": "00000000-0000-4000-8000-00000000ffff"}),
        ),
        (
            "get_native_proof_graph",
            json!({"release_id": "00000000-0000-4000-8000-00000000ffff", "name": "sample"}),
        ),
        ("get_account_limits", json!({})),
    ];
    // Checks of submitted exports are off here (QED_EXPORT_CHECKS names no environment), so their
    // tools are not listed; tests/check_intake.rs lists and calls them while on.
    for name in qed_web::mcp::CHECK_TOOLS {
        assert!(
            tools.iter().all(|t| t["name"] != name),
            "{name} is listed while checks are off"
        );
    }
    let called: BTreeSet<&str> = calls.iter().map(|(n, _)| *n).collect();
    for t in &tools {
        let n = t["name"].as_str().unwrap_or("");
        assert!(called.contains(n), "tool {n} is not called by this test");
    }
    for (i, (tool, args)) in calls.iter().enumerate() {
        let body = json!({"jsonrpc": "2.0", "id": 10 + i, "method": "tools/call",
            "params": {"name": tool, "arguments": args}});
        let r: Value = serde_json::from_str(&mcp(body.to_string()).await.body).expect("json-rpc");
        let res = &r["result"];
        let out = &res["structuredContent"];
        let schema = tools
            .iter()
            .find(|t| t["name"] == *tool)
            .map(|t| t["outputSchema"].clone())
            .expect("outputSchema");
        let found = check(out, &schema, &schema, Mode::Strict);
        assert!(
            found.is_empty(),
            "{tool}: the answer does not fit its outputSchema: {found:?}\n{out}"
        );
        match *tool {
            "push_native_draft"
            | "get_native_draft"
            | "get_native_run"
            | "publish_native_draft"
            | "publish_collection"
            | "get_account_limits" => {
                assert_eq!(out["error"]["code"], "authentication_required");
            }
            "get_native_release" | "get_collection_release" | "get_native_proof_graph" => {
                assert_eq!(out["error"]["code"], "not_found");
            }
            "get_run_file" => {}
            "get_feed" if args["tab"] == "you" => {
                assert_eq!(out["error"]["code"], "authentication_required");
                assert!(
                    out["error"]["next"]
                        .as_str()
                        .unwrap_or("")
                        .contains("Authorization"),
                    "{out}"
                );
            }
            "resolve_package" => assert_eq!(out["error"]["code"], "unavailable"),
            // project without name: the error says what the tool takes.
            "get_theorem" if args.get("name").is_none() && args.get("path").is_none() => {
                assert_eq!(out["error"]["code"], "bad_request", "{out}");
                assert!(
                    out["error"]["next"]
                        .as_str()
                        .is_some_and(|n| n.contains("path")),
                    "{out}"
                );
            }
            "get_theorem" if args.get("path").is_some() => {
                assert_ne!(res["isError"], true, "{tool} failed: {out}");
                assert_eq!(out["name"], "Nat.exists_infinite_primes", "{out}");
                assert_eq!(
                    out["path"],
                    "/leanprover-community/mathlib4/Nat.exists_infinite_primes"
                );
            }
            _ => assert_ne!(res["isError"], true, "{tool} failed: {out}"),
        }
    }

    // MCP refuses arguments that do not fit the input schema, and says what fits.
    for (tool, args, says) in [
        (
            "search_theorems",
            json!({"field": 123}),
            "field must be a string or null; it was a number (123).",
        ),
        (
            "search_theorems",
            json!({"limit": 0}),
            "limit must be from 1 to 50; it was 0.",
        ),
        (
            "search_theorems",
            json!({"limit": 500}),
            "limit must be from 1 to 50; it was 500.",
        ),
        (
            "find_statement",
            json!({"statement": "theorem t : True", "limit": 500}),
            "limit must be from 1 to 50; it was 500.",
        ),
        (
            "search_theorems",
            json!({"limit": "5"}),
            "limit must be an integer or null; it was a string (\"5\").",
        ),
        (
            "get_step_log",
            json!({"id": vid, "step": "4"}),
            "step must be an integer; it was a string (\"4\").",
        ),
        (
            "get_theorem",
            json!({"project": ["x"], "name": "y"}),
            "project must be a string or null; it was an array.",
        ),
        (
            "get_theorem",
            json!({"name": "y"}),
            "get_theorem needs either path, or project and name together.",
        ),
        (
            "search_theorems",
            json!({"status": "maybe"}),
            "status must be one of verified, conditional",
        ),
        (
            "get_feed",
            json!({"tab": "x"}),
            "tab must be one of following, all, you",
        ),
        ("get_profile", json!({}), "handle is required."),
        (
            "list_fields",
            json!({"x": 1}),
            "x is not an argument of this tool.",
        ),
        (
            "list_toolchains",
            json!({"x": 1}),
            "x is not an argument of this tool.",
        ),
    ] {
        let body = json!({"jsonrpc": "2.0", "id": 99, "method": "tools/call",
            "params": {"name": tool, "arguments": args}});
        let r: Value = serde_json::from_str(&mcp(body.to_string()).await.body).expect("json-rpc");
        let e = &r["result"]["structuredContent"]["error"];
        assert_eq!(r["result"]["isError"], true, "{tool} {args}: {r}");
        assert_eq!(e["code"], "bad_request", "{tool} {args}: {e}");
        assert!(
            e["message"].as_str().unwrap_or("").contains(says),
            "{tool} {args}: {e}"
        );
        assert!(
            e["next"]
                .as_str()
                .unwrap_or("")
                .starts_with(&format!("{tool} takes")),
            "{tool} {args}: {e}"
        );
    }
    db.drop().await;
}

/// The shape of a JSON value: its object keys at every level, the first element of an array.
fn shape(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), shape(x))).collect()),
        Value::Array(a) => match a.first() {
            Some(x) => Value::Array(vec![shape(x)]),
            None => Value::Array(vec![]),
        },
        _ => Value::Null,
    }
}

/// Keys the documented output has that the real one lacks, or the other way round.
fn shape_differs(doc: &Value, real: &Value, path: &str, out: &mut Vec<String>) {
    match (doc, real) {
        (Value::Object(a), Value::Object(b)) => {
            for k in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
                match (a.get(k), b.get(k)) {
                    (Some(x), Some(y)) => shape_differs(x, y, &format!("{path}.{k}"), out),
                    (Some(_), None) => out.push(format!("{path}.{k} is documented but not sent")),
                    (None, Some(_)) => out.push(format!("{path}.{k} is sent but not documented")),
                    (None, None) => {}
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if let (Some(x), Some(y)) = (a.first(), b.first()) {
                shape_differs(x, y, &format!("{path}[]"), out);
            }
        }
        _ => {}
    }
}

#[tokio::test]
async fn the_docs_agents_read_match_the_code() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let api_md = include_str!("../../../docs/api.md");
    let mcp_md = include_str!("../../../docs/mcp.md");
    let skill = include_str!("../../../skill/qed/SKILL.md");
    let connect = a.get("/connect").await.body;
    let connect_md = a.get("/connect.md").await.body;
    let llms = a.get("/llms.txt").await.body;
    for (_, path) in qed_web::openapi::PATHS {
        for (doc, text) in [
            ("docs/api.md", api_md),
            ("/connect", connect.as_str()),
            ("/connect.md", connect_md.as_str()),
        ] {
            assert!(text.contains(path), "{doc} does not name {path}");
        }
    }
    for t in qed_web::mcp::tools() {
        for (doc, text) in [
            ("docs/mcp.md", mcp_md),
            ("skill/qed/SKILL.md", skill),
            ("/connect", connect.as_str()),
            ("/connect.md", connect_md.as_str()),
        ] {
            assert!(
                text.contains(t.name.as_ref()),
                "{doc} does not name the tool {}",
                t.name
            );
        }
    }
    // Nothing the agents read offers a pair pasted as text, or claims six kernels for every run.
    for (doc, text) in [
        ("llms.txt", llms.as_str()),
        ("/connect.md", connect_md.as_str()),
        ("/connect", connect.as_str()),
        ("docs/api.md", api_md),
    ] {
        assert!(
            !text.contains("challenge and a solution")
                || text.contains("not_supported")
                || text.contains("refuse"),
            "{doc} offers a challenge and a solution"
        );
        assert!(!text.contains("six kernels"), "{doc} claims six kernels");
    }

    // The examples in docs/api.md run against this server and print what the doc shows.
    if std::process::Command::new("jq")
        .arg("--version")
        .output()
        .is_err()
    {
        panic!("jq is not installed; the docs/api.md examples need it");
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = a.router.clone();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let base = format!("http://{addr}");
    let failures = example_failures(api_md, &base, "").await;
    assert!(
        failures.is_empty(),
        "docs/api.md examples:\n{}",
        failures.join("\n\n")
    );
    // AGT3-7: the MCP examples run too, with the headers the page sets once.
    let headers = "HEADERS=\"-H content-type:application/json -H accept:application/json,text/event-stream -H mcp-protocol-version:2025-06-18\"\n";
    let failures = example_failures(mcp_md, &base, headers).await;
    assert!(
        failures.is_empty(),
        "docs/mcp.md examples:\n{}",
        failures.join("\n\n")
    );
    db.drop().await;
}

/// Runs the `$ curl` examples of a doc's console blocks against `base` and compares the JSON each
/// prints with the JSON the doc shows, by shape. A command goes on while a line ends with `\` or
/// the next line is indented. Returns what disagrees.
async fn example_failures(md: &str, base: &str, prelude: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut rest = md;
    while let Some(i) = rest.find("```console\n") {
        let after = &rest[i + 11..];
        let end = after.find("\n```").expect("a closed block");
        blocks.push(&after[..end]);
        rest = &after[end..];
    }
    assert!(blocks.len() >= 3, "{} console blocks", blocks.len());
    let mut failures = Vec::new();
    for block in blocks {
        // Commands start with "$ curl" and go on while a line ends with "\" or a quote is open;
        // the lines after a command up to the next one are its documented output.
        let open_quote = |s: &str| s.matches('\'').count() % 2 == 1;
        let mut cmds: Vec<(String, String)> = Vec::new();
        let mut cont = false;
        for line in block.lines() {
            // A step's log may itself print "$ …"; the examples are curl calls.
            if let Some(c) = line
                .strip_prefix("$ ")
                .filter(|c| c.starts_with("curl ") || c.contains("=$(curl "))
            {
                cmds.push((c.to_string(), String::new()));
                cont = c.ends_with('\\') || open_quote(c);
            } else if cont {
                let last = cmds.last_mut().expect("a command");
                last.0.push('\n');
                last.0.push_str(line);
                cont = line.ends_with('\\') || open_quote(&last.0);
            } else if let Some(last) = cmds.last_mut() {
                last.1.push_str(line);
                last.1.push('\n');
            }
        }
        let mut script = format!("set -u\n{prelude}");
        for (c, _) in &cmds {
            let c = c.replace("http://127.0.0.1:8791", base);
            script.push_str(&format!(
                "{{\n{c}\n}} 2>&1; printf '\\n@@QED-EXIT %s@@\\n' $?\n"
            ));
        }
        let out = tokio::task::spawn_blocking(move || {
            std::process::Command::new("sh")
                .arg("-c")
                .arg(script)
                .output()
                .expect("sh runs")
        })
        .await
        .expect("join");
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let parts: Vec<&str> = text.split("@@QED-EXIT ").collect();
        for (i, (cmd, documented)) in cmds.iter().enumerate() {
            let real = parts[i]
                .rsplit_once("@@\n")
                .map(|(_, r)| r)
                .unwrap_or(parts[i]);
            let code = parts
                .get(i + 1)
                .and_then(|p| p.split("@@").next())
                .unwrap_or("?");
            let first = cmd.lines().next().unwrap_or("");
            if code != "0" || real.contains("jq: error") {
                failures.push(format!("`{first}` exited {code}:\n{real}"));
                continue;
            }
            if let (Ok(d), Ok(r)) = (
                serde_json::from_str::<Value>(documented.trim()),
                serde_json::from_str::<Value>(real.trim()),
            ) {
                let mut diff = Vec::new();
                shape_differs(&shape(&d), &shape(&r), "", &mut diff);
                if !diff.is_empty() {
                    failures.push(format!("`{first}`: {}", diff.join("; ")));
                }
            } else if let (Ok(_), Err(_)) = (
                serde_json::from_str::<Value>(documented.trim()),
                serde_json::from_str::<Value>(real.trim()),
            ) {
                failures.push(format!("`{first}` documents JSON and printed:\n{real}"));
            }
        }
    }
    failures
}
