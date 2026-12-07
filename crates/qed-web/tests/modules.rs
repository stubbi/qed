//! Verified modules over REST and MCP (ADR 0023): a private module is seen only by the
//! verification client whose run recorded it, the compiled file downloads with its hash, and a run
//! that reused a module says so on its page, in its API answer and on its theorem's page. Needs
//! `DATABASE_URL`; without it the test prints a note and passes.

mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use common::*;
use qed_core::blob::{BlobStore, LocalBlobStore};
use qed_core::module::KeyInputs;
use serde_json::{Value, json};
use sqlx::PgPool;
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
async fn private_module(pool: &PgPool, owner: Uuid, compiled: &[u8]) -> (String, String) {
    let candidate: Uuid = sqlx::query_scalar(
        "insert into candidates (source_id, external_id, kind, visibility, owner_id)
         values ('submissions', 'private-pair', 'pair', 'private', $1) returning id",
    )
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap();
    let vid: Uuid = sqlx::query_scalar(
        "insert into verifications (candidate_id, environment_id, verifier_version, started_at,
             finished_at, result, attestation, attestation_sha256, visibility)
         values ($1, $2, 'test', now(), now(), 'pass', '{}', $3, 'private') returning id",
    )
    .bind(candidate)
    .bind(ENV)
    .bind("e".repeat(64))
    .fetch_one(pool)
    .await
    .unwrap();
    let inputs = KeyInputs {
        environment: ENV.into(),
        lean_sha256: "1".repeat(64),
        module: "Private.Statement".into(),
        source_sha256: "2".repeat(64),
        imports: vec![],
    };
    let sha = qed_core::sha256_hex(compiled);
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
    (inputs.key(), sha)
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
    let (key, sha) = private_module(&db.pool, alice, &compiled).await;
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
    assert_eq!(v["compiled"]["sha256"], sha.as_str());
    assert_eq!(v["verification"]["url"], Value::Null, "no public page");
    assert!(v["verified_at"].as_str().is_some_and(|d| d.ends_with('Z')));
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

    // The compiled file, with its hash.
    let r = get(Some(as_alice.clone()), format!("{url}/compiled")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.headers["x-qed-sha256"], sha.as_str());
    assert_eq!(r.headers["content-type"], "application/octet-stream");
    assert_eq!(r.body.as_bytes(), compiled.as_slice());

    // find, over REST and MCP, as each requester.
    let body = json!({"environment": ENV, "module": "Private.Statement", "source_sha256": "2".repeat(64), "imports": []}).to_string();
    for (auth, found) in [
        (Some(&as_alice), true),
        (Some(&as_bob), false),
        (None, false),
    ] {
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
    let r = a.get("/api/v1/modules/NOT-A-KEY").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("find"), "{}", r.body);
    let _ = std::fs::remove_dir_all(&blobs_dir);
    db.drop().await;
}

/// A run that reused a statement module says so: on its page, in the API's steps, and on its
/// theorem's page and record, each naming the earlier attestation.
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

    let page = a.get(&format!("/v/{vid}")).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body.contains(&format!(
            "Reused from attestation <a href=\"/v/{earlier}\"><code>{from}</code></a>"
        )),
        "{}",
        page.body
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
        format!("https://qedsquare.com/v/{earlier}")
    );

    let page = a.get(&format!("/t/{slug}")).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body
            .contains("<dt>Reused</dt><dd><code>OMAStatements.S_1</code>")
            && page.body.contains(&format!(
                "<a href=\"/v/{earlier}\">attestation <code>ffffffffffff</code></a>"
            )),
        "{}",
        page.body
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
