//! Module records over REST and MCP (ADR 0023): a private module is seen only by the
//! verification client whose run recorded it, the compiled file downloads with its hash, and a run
//! that reused a module says so on its page, in its API answer and on its theorem's page. Needs
//! `DATABASE_URL`; without it the test prints a note and passes.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use futures::StreamExt;
use http_body_util::BodyExt;
use qed_core::blob::{BlobStore, LocalBlobStore};
use qed_core::module::KeyInputs;
use serde_json::{Value, json};
use sha2::Digest;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const ENV: &str = "v4.33.1-0df444a3";

/// A verification client with a current credential; returns its identity and token.
async fn client(pool: &PgPool, handle: &str, n: u8) -> (Uuid, String) {
    let owner: Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('agent', $1, $1) returning id",
    )
    .bind(handle)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into verification_clients (owner_id, environments, items_per_hour, in_flight, bytes_per_hour, enabled)
         values ($1, $2, 10, 10, 1000000, true)",
    )
    .bind(owner)
    .bind(vec![ENV.to_string()])
    .execute(pool)
    .await
    .unwrap();
    let token = format!("qedv_{}", format!("{n:x}").repeat(64).get(..64).unwrap());
    sqlx::query(
        "insert into verification_client_tokens (owner_id, token_sha256, expires_at)
         values ($1, $2, now() + interval '1 day')",
    )
    .bind(owner)
    .bind(qed_core::sha256_hex(token.as_bytes()))
    .execute(pool)
    .await
    .unwrap();
    (owner, token)
}

/// A private run of `owner`'s that recorded one module whose compiled bytes are `compiled`.
/// The batch item's evidence URL is the record's `api_url`.
async fn private_module(
    pool: &PgPool,
    owner: Uuid,
    compiled: &[u8],
) -> (KeyInputs, String, Uuid, Uuid) {
    let candidate: Uuid = sqlx::query_scalar(
        "insert into candidates (source_id, external_id, kind, visibility, owner_id, payload)
         values ('submissions', 'private-pair', 'pair', 'private', $1, $2) returning id",
    )
    .bind(owner)
    .bind(json!({"environment": ENV}))
    .fetch_one(pool)
    .await
    .unwrap();
    let job: Uuid = sqlx::query_scalar(
        "insert into jobs (kind, state, locked_by, attempts) values ('verify', 'running', 'test', 1) returning id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let batch: Uuid = sqlx::query_scalar(
        "insert into verification_batches (owner_id, request_id, request_sha256, item_count, body_bytes)
         values ($1, gen_random_uuid(), $2, 1, 100) returning id",
    )
    .bind(owner)
    .bind("3".repeat(64))
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into verification_batch_items (batch_id, ordinal, client_key, candidate_id, job_id)
         values ($1, 0, 'k', $2, $3)",
    )
    .bind(batch)
    .bind(candidate)
    .bind(job)
    .execute(pool)
    .await
    .unwrap();
    let inputs = KeyInputs {
        environment: ENV.into(),
        environment_image: String::new(),
        lean_sha256: "1".repeat(64),
        module: "Private.Statement".into(),
        source_sha256: "2".repeat(64),
        imports: vec![],
    };
    let sha = qed_core::sha256_hex(compiled);
    let vid = record_batch_attempt(pool, candidate, job, &inputs, &sha, true).await;

    let mut tx = pool.begin().await.unwrap();
    let n = qed_core::db::modules::record(
        &mut tx,
        vid,
        "unchecked",
        &[qed_core::db::modules::NewModule {
            inputs: inputs.clone(),
            compiled_sha256: sha.clone(),
            compiled_bytes: compiled.len() as u64,
            step: "build:challenge:Private.Statement".into(),
        }],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(n, 1);
    (inputs, sha, candidate, job)
}

/// Record an ordinary completed attempt through the engine's evidence writer.
async fn record_batch_attempt(
    pool: &PgPool,
    candidate: Uuid,
    job: Uuid,
    inputs: &KeyInputs,
    compiled: &str,
    fault: bool,
) -> Uuid {
    use qed_core::attestation::Attestation;
    use qed_core::db::{jobs, record, registry::CandidateInput, runs};
    let run = Uuid::new_v4();
    runs::create_run(pool, run, Some(candidate), Some(job), "pair", "qed", ENV)
        .await
        .unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    let steps = [
        (
            "build:challenge:Private.Statement",
            "build",
            "ok",
            json!({"module_key": inputs.key(), "olean_sha256": compiled}),
        ),
        ("check:modules", "analyze", "ok", json!({})),
        (
            "kernel:lean",
            "kernel",
            "ok",
            json!({"input": "module", "own": true, "family": "lean"}),
        ),
        (
            "compare:comparator",
            "compare",
            if fault { "fault" } else { "ok" },
            json!({}),
        ),
    ];
    let steps = steps
        .into_iter()
        .enumerate()
        .map(|(idx, (name, kind, verdict, outputs))| {
            json!({
                "idx": idx, "name": name, "kind": kind, "command": [], "image": "test",
                "sandbox": "job:gvisor", "started_at": now, "finished_at": now,
                "wall_ms": 0, "cpu_ms": 0, "peak_memory_bytes": 0, "exit_code": 0,
                "signal": null, "verdict": verdict, "reason": if verdict == "fault" { "comparator timed out" } else { "" }, "log": null, "outputs": outputs
            })
        })
        .collect::<Vec<_>>();
    let a: Attestation = serde_json::from_value(json!({
        "schema": qed_core::attestation::SCHEMA,
        "subject": {"kind": "pair", "source": "submissions", "external_id": candidate,
            "origin": null, "inputs": [{"role": "challenge", "module": inputs.module,
                "path": "Private/Statement.lean", "sha256": inputs.source_sha256, "bytes": 1}],
            "target": "Private.Statement.main", "target_module": inputs.module, "candidates": []},
        "environment": {"id": ENV, "toolchain": "leanprover/lean4:v4.33.1", "lean_githash": "test",
            "packages": {}, "images": {}, "tools": [{"name": "lean", "version": "test",
                "sha256": inputs.lean_sha256, "from": "test"}], "verifier": "test",
            "verifier_sha256": "test", "kernel_profile": "test"},
        "steps": steps, "evidence": {"exports": [], "declarations": {"count": 0, "sha256": ""},
            "reference_constants": 0, "reference_sha256": ""},
        "claim": {"result": if fault { "fault" } else { "pass" },
            "reason": if fault { "comparator timed out" } else { "" }, "polarity": "proof", "theorem": null,
            "target": "Private.Statement.main", "axioms": [], "conditional": false, "kernels": {}},
        "run": {"runner": "qed", "operated_by": "qed", "run_id": run, "started_at": now,
            "finished_at": now, "host": "test", "limits": {}}
    }))
    .unwrap();
    let a = a.seal().unwrap();
    let mut tx = pool.begin().await.unwrap();
    let recorded = record::record(
        &mut tx,
        run,
        Some(CandidateInput::initial(candidate)),
        None,
        &a,
        &[],
        &[],
    )
    .await
    .unwrap();
    if fault {
        assert!(
            jobs::retry_fault(&mut *tx, job, "test", &a.claim.reason)
                .await
                .unwrap()
        );
    } else {
        assert!(jobs::complete(&mut *tx, job, "test").await.unwrap());
    }
    tx.commit().await.unwrap();
    recorded.verification_id
}

async fn narrow_grant(pool: &PgPool, owner: Uuid) {
    sqlx::query(
        "update verification_clients set environments = array['v4.36.0-other'] where owner_id = $1",
    )
    .bind(owner)
    .execute(pool)
    .await
    .unwrap();
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

#[tokio::test]
async fn private_modules_are_seen_only_by_their_client() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let (alice, alice_token) = client(&db.pool, "agent:alice", 0xa).await;
    let (_, bob_token) = client(&db.pool, "agent:bob", 0xb).await;
    let compiled = b"compiled module bytes".to_vec();
    let (inputs, sha, candidate, job) = private_module(&db.pool, alice, &compiled).await;
    let key = inputs.key();
    let blobs_dir = std::env::temp_dir().join(format!("qed-modules-{}", Uuid::new_v4().simple()));
    let blobs: Arc<dyn BlobStore> = Arc::new(LocalBlobStore::new(&blobs_dir));
    blobs.put(compiled.clone()).await.unwrap();
    let a = app_seeded(&db.pool, |st| st.blobs = Some(blobs.clone())).await;

    let url = format!("/api/v1/modules/{key}");
    let as_alice = bearer(&alice_token);
    let as_bob = bearer(&bob_token);
    let get = |auth: Option<String>, path: String| {
        let a = &a;
        async move {
            let mut h = vec![("accept", "application/json")];
            if let Some(v) = &auth {
                h.push(("authorization", v.as_str()));
            }
            a.req("GET", &path, &h, None).await
        }
    };

    let r = get(Some(as_alice.clone()), url.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["visibility"], "private");
    assert_eq!(v["status"], "unchecked");
    assert!(v["note"].as_str().unwrap().contains("if they run"));
    assert_eq!(v["compiled"]["sha256"], sha.as_str());
    assert_eq!(v["verification"]["url"], Value::Null, "no public page");
    let evidence = v["verification"]["api_url"].as_str().unwrap();
    let evidence = evidence.strip_prefix("https://qedsquare.com").unwrap();
    let original = get(Some(as_alice.clone()), evidence.to_string()).await;
    assert_eq!(original.status, StatusCode::OK, "{}", original.body);
    let original: Value = serde_json::from_str(&original.body).unwrap();
    assert_eq!(original["verification_id"], v["verification"]["id"]);
    assert_eq!(
        original["attestation_sha256"],
        v["verification"]["attestation_sha256"]
    );
    let latest_url = evidence.split('?').next().unwrap().to_string();
    // The batch polls as incomplete while the first attempt's job waits for a retry.
    let latest = get(Some(as_alice.clone()), latest_url.clone()).await;
    assert_eq!(latest.status, StatusCode::NOT_FOUND);
    sqlx::query(
        "update jobs set state = 'running', locked_by = 'test', attempts = 2 where id = $1",
    )
    .bind(job)
    .execute(&db.pool)
    .await
    .unwrap();
    let next = record_batch_attempt(&db.pool, candidate, job, &inputs, &sha, false).await;
    // This later verification exists but did not record this module. An exact
    // lookup cannot return the previous attempt's module record.
    let absent = get(
        Some(as_alice.clone()),
        format!("{url}?verification_id={next}"),
    )
    .await;
    assert_eq!(absent.status, StatusCode::NOT_FOUND, "{}", absent.body);
    let invalid = get(
        Some(as_alice.clone()),
        format!("{latest_url}?verification_id=not-a-uuid"),
    )
    .await;
    assert_eq!(invalid.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::from_str::<Value>(&invalid.body).unwrap()["error"]["code"],
        "bad_request"
    );
    let latest = get(Some(as_alice.clone()), latest_url).await;
    assert_eq!(latest.status, StatusCode::OK, "{}", latest.body);
    let latest: Value = serde_json::from_str(&latest.body).unwrap();
    assert_eq!(latest["verification_id"], next.to_string());
    assert_ne!(latest["verification_id"], original["verification_id"]);
    let again = get(Some(as_alice.clone()), evidence.to_string()).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(
        serde_json::from_str::<Value>(&again.body).unwrap(),
        original
    );
    assert_eq!(again.headers["cache-control"], "private, no-store");
    let original = get(Some(as_bob.clone()), evidence.to_string()).await;
    assert_eq!(original.status, StatusCode::NOT_FOUND);
    assert_eq!(
        get(None, evidence.to_string()).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert!(
        v["verification"]["finished_at"]
            .as_str()
            .is_some_and(|d| d.ends_with('Z'))
    );
    assert!(v.get("verified_at").is_none());
    let upper = get(
        Some(as_alice.clone()),
        url.to_uppercase()
            .replace("/API/V1/MODULES/", "/api/v1/modules/"),
    )
    .await;
    assert_eq!(
        upper.status,
        StatusCode::OK,
        "a key in capitals is the same key"
    );
    assert_eq!(r.headers["cache-control"], "private, no-store");

    // Another client, the public and any other credential find nothing, exactly as for a key
    // nobody recorded.
    let missing = get(None, format!("/api/v1/modules/{}", "9".repeat(64))).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let missing: Value = serde_json::from_str(&missing.body).unwrap();
    for auth in [
        None,
        Some(as_bob.clone()),
        Some("Bearer qed_not_a_verification_token".to_string()),
    ] {
        let r = get(auth.clone(), url.clone()).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{auth:?}: {}", r.body);
        let v: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(
            v["error"]["message"].as_str().map(|m| m.replace(&key, "K")),
            missing["error"]["message"]
                .as_str()
                .map(|m| m.replace(&"9".repeat(64), "K")),
            "{auth:?}"
        );
        let r = get(auth.clone(), format!("{url}/compiled")).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{auth:?}");
    }
    let stale = get(
        Some(bearer(&format!("qedv_{}", "c".repeat(64)))),
        url.clone(),
    )
    .await;
    assert_eq!(stale.status, StatusCode::UNAUTHORIZED, "{}", stale.body);
    assert!(stale.body.contains("verification_authentication_required"));
    let exact = format!(
        "{url}?verification_id={}",
        v["verification"]["id"].as_str().unwrap()
    );
    let stale_exact = get(
        Some(bearer(&format!("qedv_{}", "c".repeat(64)))),
        exact.clone(),
    )
    .await;
    assert_eq!(stale_exact.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        get(Some("Bearer qed_not_a_verification_token".into()), exact)
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    // The compiled file, with its hash.
    let r = get(Some(as_alice.clone()), format!("{url}/compiled")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.headers["x-qed-sha256"], sha.as_str());
    assert_eq!(r.headers["content-type"], "application/octet-stream");
    assert_eq!(r.body.as_bytes(), compiled.as_slice());

    // find, over REST and MCP, as each requester.
    let body = json!({"environment": ENV, "module": "Private.Statement", "source_sha256": "2".repeat(64), "imports": []}).to_string();
    for (auth, found, narrowed) in [
        (Some(&as_alice), true, false),
        (Some(&as_bob), false, false),
        (None, false, false),
        (Some(&as_alice), false, true),
    ] {
        if narrowed {
            // The token still belongs to Alice, but no longer covers this batch's environment.
            narrow_grant(&db.pool, alice).await;
            for path in [url.clone(), format!("{url}/compiled"), evidence.to_string()] {
                let r = get(Some(as_alice.clone()), path).await;
                assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
                assert!(!r.body.contains(&sha));
            }
        }
        let mut h = vec![("content-type", "application/json")];
        if let Some(v) = auth {
            h.push(("authorization", v.as_str()));
        }
        let r = a.req("POST", "/api/v1/modules/find", &h, Some(&body)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let v: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(v["module"].is_object(), found, "{auth:?}: {v}");
        assert_eq!(v["answer"].as_str().unwrap().starts_with("Yes"), found);

        h.push(("accept", "application/json, text/event-stream"));
        h.push(("mcp-protocol-version", "2025-06-18"));
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "find_module", "arguments": serde_json::from_str::<Value>(&body).unwrap()}});
        let r = a.req("POST", "/mcp", &h, Some(&call.to_string())).await;
        let v: Value = serde_json::from_str(&r.body).unwrap();
        let out = &v["result"]["structuredContent"];
        assert!(out.get("error").is_none(), "{v}");
        assert_eq!(out["module"].is_object(), found, "{v}");

        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "get_module", "arguments": {"key": key}}});
        let r = a.req("POST", "/mcp", &h, Some(&call.to_string())).await;
        let v: Value = serde_json::from_str(&r.body).unwrap();
        let out = &v["result"]["structuredContent"];
        if found {
            assert_eq!(out["key"], key.as_str(), "{v}");
        } else {
            assert_eq!(out["error"]["code"], "not_found", "{v}");
        }
    }

    // Inputs that cannot name a module say which one and what to send.
    let r = a
        .req(
            "POST",
            "/api/v1/modules/find",
            &[("content-type", "application/json")],
            Some(&json!({"environment": ENV, "module": "M", "source_sha256": "xyz"}).to_string()),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("source_sha256"), "{}", r.body);
    // An environment QED does not have is an error over REST and MCP, never a miss.
    let typo = json!({"environment": "v4.33.1-0df444a", "module": "Private.Statement", "source_sha256": "2".repeat(64), "imports": []});
    let r = a
        .req(
            "POST",
            "/api/v1/modules/find",
            &[("content-type", "application/json")],
            Some(&typo.to_string()),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["error"]["code"], "unknown_environment", "{v}");
    assert!(v["error"]["next"].as_str().unwrap().contains("environment"));
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "find_module", "arguments": typo}});
    let r = a
        .req(
            "POST",
            "/mcp",
            &[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
                ("mcp-protocol-version", "2025-06-18"),
            ],
            Some(&call.to_string()),
        )
        .await;
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(
        v["result"]["structuredContent"]["error"]["code"], "unknown_environment",
        "{v}"
    );
    let r = a.get("/api/v1/modules/NOT-A-KEY").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("find"), "{}", r.body);
    let _ = std::fs::remove_dir_all(&blobs_dir);
    db.drop().await;
}

/// A run that reused a statement module says so: on its page, in the API's steps, and on its
/// theorem's page and record, each naming the earlier attestation.
/// A record's compiled URL keeps naming its own bytes after another run records the same key.
#[tokio::test]
async fn a_compiled_url_names_the_records_bytes_after_a_later_public_build() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let (owner, token) = client(&db.pool, "agent:owner", 0xa).await;
    let (_, other_token) = client(&db.pool, "agent:other", 0xb).await;
    let private_bytes = b"first compiled module".to_vec();
    let (inputs, private_sha, _, _) = private_module(&db.pool, owner, &private_bytes).await;
    let blobs_dir = std::env::temp_dir().join(format!("qed-modules-{}", Uuid::new_v4().simple()));
    let blobs: Arc<dyn BlobStore> = Arc::new(LocalBlobStore::new(&blobs_dir));
    blobs.put(private_bytes.clone()).await.unwrap();
    let a = app_seeded(&db.pool, |st| st.blobs = Some(blobs.clone())).await;
    let auth = bearer(&token);
    let headers = [("authorization", auth.as_str())];
    let lookup = format!("/api/v1/modules/{}", inputs.key());
    let r = a.req("GET", &lookup, &headers, None).await;
    assert_eq!(r.status, StatusCode::OK);
    let private: Value = serde_json::from_str(&r.body).unwrap();
    let private_url = private["compiled"]["url"]
        .as_str()
        .unwrap()
        .strip_prefix("https://qedsquare.com")
        .unwrap();
    let r = a.req("GET", private_url, &headers, None).await;
    assert_eq!(r.body.as_bytes(), private_bytes);

    // An independent public run of the same inputs compiles to different bytes.
    let candidate: Uuid = sqlx::query_scalar("insert into candidates (source_id, external_id, kind, visibility) values ('submissions', 'public-pair', 'pair', 'public') returning id")
        .fetch_one(&db.pool).await.unwrap();
    let job: Uuid = sqlx::query_scalar("insert into jobs (kind, state, locked_by, attempts) values ('verify', 'running', 'test', 1) returning id")
        .fetch_one(&db.pool).await.unwrap();
    let public_bytes = b"another compiled module".to_vec();
    let public_sha = blobs.put(public_bytes.clone()).await.unwrap();
    let vid = record_batch_attempt(&db.pool, candidate, job, &inputs, &public_sha, false).await;
    let mut tx = db.pool.begin().await.unwrap();
    assert_eq!(
        qed_core::db::modules::record(
            &mut tx,
            vid,
            "unchecked",
            &[qed_core::db::modules::NewModule {
                inputs: inputs.clone(),
                compiled_sha256: public_sha.clone(),
                compiled_bytes: public_bytes.len() as u64,
                step: "build:challenge:Private.Statement".into(),
            }]
        )
        .await
        .unwrap(),
        1
    );
    tx.commit().await.unwrap();

    // Metadata must use the same exact record selector as the compiled URL.
    // An accessible public record of this key must never substitute for the
    // pinned private record, even when the request cannot see that private record.
    let private_id = private["verification"]["id"].as_str().unwrap();
    let private_lookup = format!("{lookup}?verification_id={private_id}");
    let public_lookup = format!("{lookup}?verification_id={vid}");
    let r = a.req("GET", &private_lookup, &headers, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(serde_json::from_str::<Value>(&r.body).unwrap(), private);
    assert_eq!(r.headers["cache-control"], "private, no-store");
    let public_exact = a.req("GET", &public_lookup, &[], None).await;
    assert_eq!(public_exact.status, StatusCode::OK, "{}", public_exact.body);
    let public_exact_body: Value = serde_json::from_str(&public_exact.body).unwrap();
    assert_eq!(public_exact_body["verification"]["id"], vid.to_string());
    assert_eq!(public_exact_body["compiled"]["sha256"], public_sha);
    assert_eq!(public_exact.headers["cache-control"], "public, max-age=300");
    let owner_default = a.req("GET", &lookup, &headers, None).await;
    assert_eq!(
        owner_default.status,
        StatusCode::OK,
        "{}",
        owner_default.body
    );
    assert_eq!(
        serde_json::from_str::<Value>(&owner_default.body).unwrap(),
        public_exact_body
    );
    let missing_id = Uuid::new_v4();
    let missing_lookup = format!("{lookup}?verification_id={missing_id}");
    let missing = a.req("GET", &missing_lookup, &headers, None).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let other = bearer(&other_token);
    for h in [&[][..], &[("authorization", other.as_str())][..]] {
        let denied = a.req("GET", &private_lookup, h, None).await;
        assert_eq!(denied.status, StatusCode::NOT_FOUND);
        assert_eq!(
            denied.body.replace(private_id, "ID"),
            missing.body.replace(&missing_id.to_string(), "ID")
        );
        assert_eq!(denied.headers["cache-control"], "no-store");
        let allowed = a.req("GET", &public_lookup, h, None).await;
        assert_eq!(allowed.status, StatusCode::OK);
        assert_eq!(
            serde_json::from_str::<Value>(&allowed.body).unwrap(),
            public_exact_body
        );
    }
    for bad in [
        format!("{lookup}?verification_id=not-a-uuid"),
        format!("{lookup}?verification_id={vid}&verification_id={private_id}"),
        format!("{lookup}?verification_id={vid}&unknown=1"),
    ] {
        let r = a.req("GET", &bad, &headers, None).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
        assert_eq!(
            serde_json::from_str::<Value>(&r.body).unwrap()["error"]["code"],
            "bad_request"
        );
    }

    // The saved link still names the first record, while an unqualified lookup prefers public.
    let r = a.req("GET", private_url, &headers, None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body.as_bytes(), private_bytes);
    assert_eq!(r.headers["x-qed-sha256"], private_sha.as_str());
    assert_eq!(r.headers["cache-control"], "private, no-store");
    let r = a.req("HEAD", private_url, &headers, None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers["content-length"], private_bytes.len().to_string());
    assert_eq!(r.headers["x-qed-sha256"], private_sha.as_str());
    let r = a
        .req(
            "GET",
            private_url,
            &[("authorization", auth.as_str()), ("range", "bytes=0-4")],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.body.as_bytes(), &private_bytes[..5]);
    let other = bearer(&other_token);
    for h in [&[][..], &[("authorization", other.as_str())][..]] {
        assert_eq!(
            a.req("GET", private_url, h, None).await.status,
            StatusCode::NOT_FOUND
        );
    }
    // A public build in the removed environment remains readable. Neither the old exact
    // selector nor a HEAD request can recover Alice's private record or its compiled bytes.
    narrow_grant(&db.pool, owner).await;
    for (method, path) in [
        ("GET", private_lookup.as_str()),
        ("GET", private_url),
        ("HEAD", private_url),
    ] {
        let r = a.req(method, path, &headers, None).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
        assert!(r.headers.get("x-qed-sha256").is_none());
    }
    let default_url = format!("{lookup}/compiled");
    let r = a.req("GET", &default_url, &headers, None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body.as_bytes(), public_bytes);
    assert_eq!(r.headers["x-qed-sha256"], public_sha.as_str());
    let r = a.req("GET", &lookup, &[], None).await;
    let public: Value = serde_json::from_str(&r.body).unwrap();
    let public_url = public["compiled"]["url"]
        .as_str()
        .unwrap()
        .strip_prefix("https://qedsquare.com")
        .unwrap();
    let r = a.req("GET", public_url, &[], None).await;
    assert_eq!(r.body.as_bytes(), public_bytes);
    assert_eq!(r.headers["x-qed-sha256"], public_sha.as_str());
    assert_eq!(
        a.req(
            "GET",
            &format!("{default_url}?verification_id=not-a-uuid"),
            &headers,
            None
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
    let _ = std::fs::remove_dir_all(&blobs_dir);
    db.drop().await;
}

#[tokio::test]
async fn a_reused_step_is_shown_with_the_attestation_it_came_from() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let (slug, vid): (String, Uuid) = sqlx::query_as(
        "select t.slug, t.latest_verification_id from theorems t join projects p on p.id = t.project_id
         where p.slug = 'open-math-agents' and t.status = 'verified' order by t.slug limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let earlier: Uuid = sqlx::query_scalar(
        "select id from verifications where id <> $1 and visibility = 'public' limit 1",
    )
    .bind(vid)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let from = "f".repeat(64);
    let step = json!({"idx": 99, "name": "build:challenge:OMAStatements.S_1", "kind": "build",
        "command": ["qed-verify", "reuse", "a".repeat(64)], "image": "local:x", "sandbox": "trusted",
        "started_at": "2026-12-07T00:00:00Z", "finished_at": "2026-12-07T00:00:00Z", "wall_ms": 3,
        "cpu_ms": 1, "peak_memory_bytes": 1, "exit_code": 0, "signal": null, "verdict": "ok",
        "counts": true, "reason": "", "log": null,
        "outputs": {"olean_sha256": "b".repeat(64), "module_key": "a".repeat(64),
                    "reused_from": from, "reused_verification": earlier.to_string()}});
    sqlx::query(
        "update verifications set attestation = jsonb_set(attestation, '{steps}',
             coalesce(attestation->'steps', '[]'::jsonb) || jsonb_build_array($2::jsonb))
         where id = $1",
    )
    .bind(vid)
    .bind(&step)
    .execute(&db.pool)
    .await
    .unwrap();
    let a = app_seeded(&db.pool, |_| {}).await;

    let page = a.get(&format!("/runs/{vid}")).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body.contains(&format!(
            "Reused from attestation <a href=\"{}\"><code>{from}</code></a>",
            qed_core::address::run_path(earlier)
        )),
        "{}",
        page.body
    );
    assert!(
        page.body
            .contains("Later checks use the reused module if they run.")
    );
    let r = a.get(&format!("/api/v1/verifications/{vid}")).await;
    let v: Value = serde_json::from_str(&r.body).unwrap();
    let reused: Vec<&Value> = v["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| !s["reused_from"].is_null())
        .collect();
    assert_eq!(reused.len(), 1, "{v}");
    assert_eq!(
        reused[0]["reused_from"]["attestation_sha256"],
        from.as_str()
    );
    assert_eq!(
        reused[0]["reused_from"]["url"],
        format!(
            "https://qedsquare.com{}",
            qed_core::address::run_path(earlier)
        )
    );

    // The theorem page leaves the reused module to its run's page, which it links.
    let address = theorem_page(&db.pool, &slug).await;
    let page = a.get(&address).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body
            .contains(&format!("href=\"{}\"", qed_core::address::run_path(vid))),
        "{}",
        page.body
    );
    let markdown = a.get(&format!("{address}.md")).await;
    assert_eq!(markdown.status, StatusCode::OK);
    assert!(
        markdown
            .body
            .contains("Later checks use the reused module if they run.")
    );
    let r = a.get(&format!("/api/v1/theorems/{slug}")).await;
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["reused_modules"][0]["module"], "OMAStatements.S_1", "{v}");
    assert_eq!(
        v["reused_modules"][0]["reused_from"]["attestation_sha256"],
        from.as_str()
    );
    db.drop().await;
}

/// A store that makes 1 MiB chunks only when asked for them, counts what it made, and refuses to
/// hand out an object whole.
struct Lazy {
    chunks: usize,
    made: Arc<AtomicUsize>,
    streams: Arc<AtomicUsize>,
}

fn lazy_chunk(i: usize) -> Vec<u8> {
    vec![(i % 251) as u8; 1 << 20]
}

#[async_trait::async_trait]
impl BlobStore for Lazy {
    async fn put(&self, _: Vec<u8>) -> anyhow::Result<String> {
        anyhow::bail!("this store is read only")
    }
    async fn get(&self, _: &str) -> anyhow::Result<Vec<u8>> {
        panic!("the download read the module whole")
    }
    async fn exists(&self, _: &str) -> anyhow::Result<bool> {
        Ok(true)
    }
    async fn stream(&self, _: &str) -> anyhow::Result<qed_core::blob::BlobStream> {
        self.streams.fetch_add(1, Ordering::SeqCst);
        let made = self.made.clone();
        Ok(Box::pin(futures::stream::iter(0..self.chunks).map(
            move |i| {
                made.fetch_add(1, Ordering::SeqCst);
                Ok(lazy_chunk(i))
            },
        )))
    }
}

/// A public record of `bytes` bytes hashing to `sha`, on a seeded public verification.
async fn public_module(pool: &PgPool, module: &str, sha: &str, bytes: i64) -> String {
    let (vid, att): (Uuid, String) = sqlx::query_as(
        "select id, attestation_sha256 from verifications where visibility = 'public' limit 1",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let key = KeyInputs {
        environment: ENV.into(),
        environment_image: String::new(),
        lean_sha256: "1".repeat(64),
        module: module.into(),
        source_sha256: "4".repeat(64),
        imports: vec![],
    }
    .key();
    sqlx::query(
        "insert into module_records (key, environment_id, module, source_sha256, lean_sha256,
             compiled_sha256, compiled_bytes, verification_id, attestation_sha256, step, status,
             visibility)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'build:challenge:M', 'kernels_accepted', 'public')",
    )
    .bind(&key)
    .bind(ENV)
    .bind(module)
    .bind("4".repeat(64))
    .bind("1".repeat(64))
    .bind(sha)
    .bind(bytes)
    .bind(vid)
    .bind(att)
    .execute(pool)
    .await
    .unwrap();
    key
}

/// A 64 MiB module goes out a chunk at a time: the store has made at most two chunks more than
/// the client has read, at every point. It is never compressed, `HEAD` reads nothing, and an
/// object that does not hash to the record ends in an error before it is whole.
#[tokio::test]
async fn a_download_streams_with_bounded_memory() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    const CHUNKS: usize = 64;
    let mut h = sha2::Sha256::new();
    for i in 0..CHUNKS {
        h.update(lazy_chunk(i));
    }
    let sha = hex::encode(h.finalize());
    let size = (CHUNKS << 20) as i64;
    let key = public_module(&db.pool, "Big.Module", &sha, size).await;
    let wrong = public_module(&db.pool, "Wrong.Module", &"f".repeat(64), size).await;
    let made = Arc::new(AtomicUsize::new(0));
    let streams = Arc::new(AtomicUsize::new(0));
    let store: Arc<dyn BlobStore> = Arc::new(Lazy {
        chunks: CHUNKS,
        made: made.clone(),
        streams: streams.clone(),
    });
    let a = app_seeded(&db.pool, |st| st.blobs = Some(store.clone())).await;
    let request = |method: &str, key: &str| {
        Request::builder()
            .method(method)
            .uri(format!("/api/v1/modules/{key}/compiled"))
            .header("host", "qedsquare.com")
            .header("accept-encoding", "gzip, br")
            .body(Body::empty())
            .unwrap()
    };

    let head = a
        .router
        .clone()
        .oneshot(request("HEAD", &key))
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers()["content-length"], size.to_string().as_str());
    assert_eq!(streams.load(Ordering::SeqCst), 0, "HEAD read the store");

    let resp = a
        .router
        .clone()
        .oneshot(request("GET", &key))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers().get("content-encoding").is_none(),
        "compressed"
    );
    assert_eq!(resp.headers()["content-length"], size.to_string().as_str());
    assert_eq!(resp.headers()["x-qed-sha256"], sha.as_str());
    let mut body = resp.into_body();
    let (mut read, mut got) = (0usize, sha2::Sha256::new());
    while let Some(frame) = body.frame().await {
        let data = frame.expect("a chunk").into_data().expect("data");
        read += data.len();
        got.update(&data);
        let chunks_read = read.div_ceil(1 << 20);
        assert!(
            made.load(Ordering::SeqCst) <= chunks_read + 2,
            "the server holds {} chunks ahead of the client",
            made.load(Ordering::SeqCst) - chunks_read
        );
    }
    assert_eq!(read, CHUNKS << 20);
    assert_eq!(hex::encode(got.finalize()), sha);

    let resp = a
        .router
        .clone()
        .oneshot(request("GET", &wrong))
        .await
        .unwrap();
    let mut body = resp.into_body();
    let mut read = 0usize;
    let mut failed = false;
    while let Some(frame) = body.frame().await {
        match frame {
            Ok(f) => read += f.into_data().map(|d| d.len()).unwrap_or(0),
            Err(_) => {
                failed = true;
                break;
            }
        }
    }
    assert!(
        failed,
        "a module that does not hash to its record ends in an error"
    );
    assert!(read < CHUNKS << 20, "and is never sent whole");
    db.drop().await;
}

/// Downloads are bounded per process and per client address, and a client that stops reading
/// loses its slot at the deadline without reading again; its body then ends with an error.
#[tokio::test]
async fn downloads_are_bounded_and_a_stalled_one_frees_its_slot() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let mut h = sha2::Sha256::new();
    for i in 0..4 {
        h.update(lazy_chunk(i));
    }
    let key = public_module(
        &db.pool,
        "Small.Module",
        &hex::encode(h.finalize()),
        4 << 20,
    )
    .await;
    let store: Arc<dyn BlobStore> = Arc::new(Lazy {
        chunks: 4,
        made: Arc::default(),
        streams: Arc::default(),
    });
    let limits = qed_web::downloads::Limits {
        slots: 2,
        per_client: 1,
        stalled: 4,
        idle: std::time::Duration::from_millis(300),
        total: std::time::Duration::from_secs(60),
    };
    let a = app_seeded(&db.pool, |st| {
        st.blobs = Some(store.clone());
        st.downloads = Arc::new(qed_web::downloads::Downloads::new(limits));
    })
    .await;
    let from = |ip: &str| {
        Request::builder()
            .uri(format!("/api/v1/modules/{key}/compiled"))
            .header("host", "qedsquare.com")
            .header("x-forwarded-for", ip)
            .body(Body::empty())
            .unwrap()
    };
    let held_a = a.router.clone().oneshot(from("192.0.2.1")).await.unwrap();
    assert_eq!(held_a.status(), StatusCode::OK);
    let again_a = a.router.clone().oneshot(from("192.0.2.1")).await.unwrap();
    assert_eq!(again_a.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(again_a.headers().contains_key("retry-after"));
    let body = again_a.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&body).contains("too_many_downloads"));
    let held_b = a.router.clone().oneshot(from("192.0.2.2")).await.unwrap();
    assert_eq!(held_b.status(), StatusCode::OK);
    let busy = a.router.clone().oneshot(from("192.0.2.3")).await.unwrap();
    assert_eq!(
        busy.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "every slot is taken"
    );
    assert!(busy.headers().contains_key("retry-after"));

    // Neither held body is read past the deadline: their slots free up by themselves, while each
    // still counts against its client until it is dropped.
    tokio::time::sleep(std::time::Duration::from_millis(450)).await;
    let late = a.router.clone().oneshot(from("192.0.2.3")).await.unwrap();
    assert_eq!(
        late.status(),
        StatusCode::OK,
        "a stalled download's slot is free"
    );
    let again_a = a.router.clone().oneshot(from("192.0.2.1")).await.unwrap();
    assert_eq!(
        again_a.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "a stalled download still counts against its client"
    );
    let late_body = late.into_body().collect().await.expect("a whole download");
    assert_eq!(late_body.to_bytes().len(), 4 << 20);
    let mut stalled = held_a.into_body();
    let first = stalled.frame().await.expect("a frame");
    assert!(
        first.is_err(),
        "a download past its deadline ends with an error"
    );
    drop(held_b);
    db.drop().await;
}

/// One byte range resumes a download: `206` with exactly those bytes and `Content-Range`, the
/// `ETag` honoured in `If-Range`, `416` past the end, and the whole file for several ranges or an
/// `If-Range` that does not match.
#[tokio::test]
async fn a_download_resumes_with_one_range() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let dir = std::env::temp_dir().join(format!("qed-range-{}", Uuid::new_v4()));
    let local = LocalBlobStore::new(&dir);
    let bytes: Vec<u8> = (0..(600 << 10)).map(|i| (i % 241) as u8).collect();
    let sha = local.put(bytes.clone()).await.unwrap();
    let len = bytes.len();
    let key = public_module(&db.pool, "Ranged.Module", &sha, len as i64).await;
    let store: Arc<dyn BlobStore> = Arc::new(local);
    let a = app_seeded(&db.pool, |st| st.blobs = Some(store.clone())).await;
    let etag = format!("\"{sha}\"");
    let get = |method: &str, headers: &[(&str, &str)]| {
        let mut r = Request::builder()
            .method(method)
            .uri(format!("/api/v1/modules/{key}/compiled"))
            .header("host", "qedsquare.com");
        for (k, v) in headers {
            r = r.header(*k, *v);
        }
        a.router.clone().oneshot(r.body(Body::empty()).unwrap())
    };
    let body = |resp: axum::response::Response| async move {
        resp.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec()
    };

    let head = get("HEAD", &[]).await.unwrap();
    assert_eq!(head.headers()["accept-ranges"], "bytes");
    assert_eq!(head.headers()["etag"], etag.as_str());

    let part = get(
        "GET",
        &[("range", "bytes=262140-262150"), ("if-range", &etag)],
    )
    .await
    .unwrap();
    assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        part.headers()["content-range"],
        format!("bytes 262140-262150/{len}").as_str()
    );
    assert_eq!(part.headers()["content-length"], "11");
    assert_eq!(part.headers()["x-qed-sha256"], sha.as_str());
    assert_eq!(body(part).await, &bytes[262140..262151]);

    let rest = get("GET", &[("range", "bytes=500000-")]).await.unwrap();
    assert_eq!(rest.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(body(rest).await, &bytes[500000..]);
    let tail = get("GET", &[("range", "bytes=-7")]).await.unwrap();
    assert_eq!(tail.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(body(tail).await, &bytes[len - 7..]);

    let past = get("GET", &[("range", &format!("bytes={len}-"))])
        .await
        .unwrap();
    assert_eq!(past.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        past.headers()["content-range"],
        format!("bytes */{len}").as_str()
    );
    assert!(
        String::from_utf8(body(past).await)
            .unwrap()
            .contains("range_not_satisfiable")
    );

    for headers in [
        &[("range", "bytes=0-1,5-6")][..],
        &[("range", "bytes=10-19"), ("if-range", "\"another\"")][..],
    ] {
        let whole = get("GET", headers).await.unwrap();
        assert_eq!(whole.status(), StatusCode::OK, "{headers:?}");
        assert_eq!(body(whole).await, bytes, "{headers:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    db.drop().await;
}

/// A client that opens a download and takes nothing of it loses its connection once the send
/// timeout passes, which drops the body and frees the client's share for its next download.
#[tokio::test]
async fn a_connection_whose_client_takes_nothing_is_closed() {
    use tokio::io::AsyncReadExt;
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    const CHUNKS: usize = 64;
    let mut h = sha2::Sha256::new();
    for i in 0..CHUNKS {
        h.update(lazy_chunk(i));
    }
    let key = public_module(
        &db.pool,
        "Big.Module",
        &hex::encode(h.finalize()),
        (CHUNKS << 20) as i64,
    )
    .await;
    let store: Arc<dyn BlobStore> = Arc::new(Lazy {
        chunks: CHUNKS,
        made: Arc::default(),
        streams: Arc::default(),
    });
    let limits = qed_web::downloads::Limits {
        per_client: 1,
        ..qed_web::downloads::Limits::default()
    };
    let a = app_seeded(&db.pool, |st| {
        st.blobs = Some(store.clone());
        st.downloads = Arc::new(qed_web::downloads::Downloads::new(limits));
    })
    .await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(qed_web::send_timeout::serve(
        listener,
        std::time::Duration::from_millis(300),
        a.router.clone(),
        async move {
            let _ = stopped.await;
        },
    ));
    let request = format!(
        "GET /api/v1/modules/{key}/compiled HTTP/1.1\r\nhost: qedsquare.com\r\nx-forwarded-for: 198.51.100.7\r\n\r\n"
    );
    let mut stalled = tokio::net::TcpStream::connect(addr).await.unwrap();
    assert_eq!(status_of(&mut stalled, &request).await, "200");
    let mut second = tokio::net::TcpStream::connect(addr).await.unwrap();
    assert_eq!(
        status_of(&mut second, &request).await,
        "429",
        "the stalled download holds the client's share"
    );
    drop(second);
    // The server fills the socket buffers, waits 300 ms, and closes the connection.
    let closed = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let mut buf = vec![0u8; 1 << 16];
        let mut taken = 0usize;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            match stalled.read(&mut buf).await {
                Ok(0) | Err(_) => break taken,
                Ok(n) => taken += n,
            }
            // Drain what the buffers held, without waiting between reads.
            loop {
                match tokio::time::timeout(
                    std::time::Duration::from_millis(50),
                    stalled.read(&mut buf),
                )
                .await
                {
                    Ok(Ok(0)) | Ok(Err(_)) => return taken,
                    Ok(Ok(n)) => taken += n,
                    Err(_) => break,
                }
            }
        }
    })
    .await
    .expect("the server closes a connection whose client takes nothing");
    assert!(closed < CHUNKS << 20, "the download ended early");
    let mut third = tokio::net::TcpStream::connect(addr).await.unwrap();
    assert_eq!(
        status_of(&mut third, &request).await,
        "200",
        "the closed download no longer counts against its client"
    );
    drop(third);
    let _ = stop.send(());
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), server).await;
    db.drop().await;
}

/// Send `request` on `conn` and read the status code of its answer.
async fn status_of(conn: &mut tokio::net::TcpStream, request: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    conn.write_all(request.as_bytes()).await.unwrap();
    let mut head = vec![0u8; 12];
    conn.read_exact(&mut head).await.unwrap();
    String::from_utf8_lossy(&head[9..12]).into_owned()
}
