mod common;

use axum::http::{StatusCode, header};
use base64::{Engine, engine::general_purpose::STANDARD};
use qed_core::db::native;
use serde_json::{Value, json};
use uuid::Uuid;

use common::{TOOLCHAIN, app, fresh_db};

#[tokio::test]
async fn native_uploads_are_private_and_idempotent() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the native API test");
        return Ok(());
    };
    let site = app(&db.pool).await;
    let owner = format!("qed_{}", "a".repeat(64));
    let other = format!("qed_{}", "b".repeat(64));
    let (token_id, _) =
        native::issue_token(&db.pool, "alice", &qed_core::sha256_hex(owner.as_bytes())).await?;
    native::issue_token(&db.pool, "bob", &qed_core::sha256_hex(other.as_bytes())).await?;
    let owner_header = format!("Bearer {owner}");
    let other_header = format!("Bearer {other}");
    let proof = qed_source::Revision::new(
        TOOLCHAIN.into(),
        "theorem proof : True := trivial".into(),
        None,
    )?;
    let body = serde_json::to_string(&proof)?;
    let push = "/api/v1/native/projects/research/drafts";

    let anonymous = site
        .req(
            "POST",
            push,
            &[("content-type", "application/json")],
            Some(&body),
        )
        .await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
    assert!(anonymous.headers.contains_key(header::WWW_AUTHENTICATE));

    let headers = [
        ("authorization", owner_header.as_str()),
        ("content-type", "application/json"),
    ];
    let draft = site.req("POST", push, &headers, Some(&body)).await;
    assert_eq!(draft.status, StatusCode::ACCEPTED, "{}", draft.body);
    assert_eq!(draft.headers[header::CACHE_CONTROL], "private, no-store");
    let status_path = draft.headers[header::LOCATION].to_str()?.to_string();
    let draft: Value = serde_json::from_str(&draft.body)?;
    assert_eq!(draft["state"], "queued");
    assert_eq!(draft["revision"], proof.id());
    let id: Uuid = serde_json::from_value(draft["id"].clone())?;

    let duplicate = site.req("POST", push, &headers, Some(&body)).await;
    assert_eq!(duplicate.status, StatusCode::OK, "{}", duplicate.body);
    let duplicate: Value = serde_json::from_str(&duplicate.body)?;
    assert_eq!(draft["id"], duplicate["id"]);
    let count: i64 =
        sqlx::query_scalar("select count(*) from jobs where payload->>'candidate' = $1")
            .bind(id.to_string())
            .fetch_one(&db.pool)
            .await?;
    assert_eq!(count, 1);

    let status = site.req("GET", &status_path, &headers, None).await;
    assert_eq!(status.status, StatusCode::OK);
    assert_eq!(status.headers[header::CACHE_CONTROL], "private, no-store");
    let stranger = site
        .req(
            "GET",
            &status_path,
            &[("authorization", &other_header)],
            None,
        )
        .await;
    assert_eq!(stranger.status, StatusCode::NOT_FOUND);

    let publish = format!("{status_path}/publish");
    let expected = json!({"verification_id": Uuid::new_v4()}).to_string();
    let early = site.req("POST", &publish, &headers, Some(&expected)).await;
    assert_eq!(early.status, StatusCode::CONFLICT);
    assert_eq!(
        site.get(&format!("/api/v1/native/releases/{id}"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert!(native::revoke_token(&db.pool, token_id).await?);
    assert_eq!(
        site.req("GET", &status_path, &headers, None).await.status,
        StatusCode::UNAUTHORIZED
    );
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn search_links_to_the_exact_published_proof() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for native proof discovery");
        return Ok(());
    };
    let site = app(&db.pool).await;
    let token = format!("qed_{}", "c".repeat(64));
    native::issue_token(&db.pool, "alice", &qed_core::sha256_hex(token.as_bytes())).await?;
    let account = native::authenticate(&db.pool, &token)
        .await?
        .expect("a token for a test account");
    let revision = qed_source::Revision::new(
        TOOLCHAIN.into(),
        "theorem Discovery.fixtureProof : True := trivial".into(),
        None,
    )?;
    let (draft, _) = native::enqueue(&db.pool, &account, "source-project", &revision).await?;
    let verification: Uuid = sqlx::query_scalar(
        "insert into verifications
            (candidate_id, verifier_version, started_at, finished_at, result,
             attestation, attestation_sha256, visibility, kind, subject_sha256)
         values ($1, 'development fixture', now(), now(), 'pass',
                 '{\"fixture\": true}', $2, 'private', 'project', $2)
         returning id",
    )
    .bind(draft)
    .bind(revision.id())
    .fetch_one(&db.pool)
    .await?;
    let query = "q=Discovery.fixtureProof";
    let api = format!("/api/v1/native/search?{query}");
    let private: Value = serde_json::from_str(&site.get(&api).await.body)?;
    assert_eq!(private["items"], json!([]));

    let theorem = |name: String| json!({"name": name, "statement": "True", "axioms": [], "status": "verified", "uses": []});
    let mut results: Vec<_> = (0..=qed_core::read::search::MATCH_CAP)
        .map(|i| theorem(format!("Discovery.fixtureProof.Other{i}")))
        .collect();
    results.push(theorem("Discovery.fixtureProof".into()));
    results.push(theorem("⊕".into()));
    let release: Uuid = sqlx::query_scalar(
        "insert into native_releases (candidate_id, verification_id, account, project, revision, results)
         values ($1, $2, 'alice', 'source-project', $3, $4) returning id",
    )
    .bind(draft)
    .bind(verification)
    .bind(serde_json::to_value(&revision)?)
    .bind(json!(results))
    .fetch_one(&db.pool)
    .await?;
    let proof_path = format!("/r/{release}/theorems/Discovery.fixtureProof");

    let result = site.get(&format!("/search?{query}&partial=1")).await;
    assert_eq!(result.status, StatusCode::OK);
    assert!(result.body.contains("Published QED proofs"));
    assert!(result.body.contains(&proof_path));
    assert!(result.body.contains("published QED proofs on this page."));
    assert!(result.body.contains("Add a word to narrow the results."));
    let end = site
        .get(&format!("/search?{query}&native_after=-1_{}", Uuid::nil()))
        .await;
    assert_eq!(end.status, StatusCode::OK);
    assert!(end.body.contains("No more ranked proofs on this page."));
    assert!(end.body.contains("Add a word to narrow the results."));

    let response = site.get(&api).await;
    assert_eq!(response.status, StatusCode::OK);
    let result: Value = serde_json::from_str(&response.body)?;
    assert_eq!(result["capped"], true);
    assert_eq!(
        result["items"][0]["url"],
        format!("https://qedsquare.com{proof_path}")
    );
    let symbolic = site.get("/api/v1/native/search?q=%E2%8A%95").await;
    assert_eq!(symbolic.status, StatusCode::OK);
    let symbolic: Value = serde_json::from_str(&symbolic.body)?;
    assert_eq!(symbolic["items"][0]["name"], "⊕");
    assert_eq!(symbolic["capped"], false);
    assert_eq!(site.get(&proof_path).await.status, StatusCode::OK);

    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn browser_sign_in_and_draft_submission_stay_on_the_qed_origin() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the browser workspace test");
        return Ok(());
    };
    let site = app(&db.pool).await;
    let token = format!("qed_{}", "d".repeat(64));
    let (token_id, _) =
        native::issue_token(&db.pool, "alice", &qed_core::sha256_hex(token.as_bytes())).await?;
    let login = format!("token={token}");
    let wrong = site
        .req(
            "POST",
            "/workspace/sign-in",
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("origin", "https://example.test"),
            ],
            Some(&login),
        )
        .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    assert!(!wrong.headers.contains_key(header::SET_COOKIE));

    let same = [
        ("content-type", "application/x-www-form-urlencoded"),
        ("origin", "https://qedsquare.com"),
    ];
    let signed = site
        .req("POST", "/workspace/sign-in", &same, Some(&login))
        .await;
    assert_eq!(signed.status, StatusCode::SEE_OTHER, "{}", signed.body);
    let set_cookie = signed.headers[header::SET_COOKIE].to_str()?;
    assert!(
        set_cookie.starts_with("__Host-qed-workspace="),
        "{set_cookie}"
    );
    assert!(
        set_cookie.contains("HttpOnly")
            && set_cookie.contains("Secure")
            && set_cookie.contains("SameSite=Strict")
    );
    assert!(!set_cookie.contains(&token));
    let cookie = set_cookie.split(';').next().unwrap();
    let workspace = site
        .req("GET", "/workspace", &[("cookie", cookie)], None)
        .await;
    assert_eq!(workspace.status, StatusCode::OK);
    assert!(workspace.body.contains("Add Lean source"));
    assert_eq!(
        workspace.headers[header::CACHE_CONTROL],
        "private, no-store"
    );

    let original = "theorem proof : True := trivial\r\n";
    let revision = qed_source::Revision::new(TOOLCHAIN.into(), original.into(), None)?;
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("project", "research")
        .append_pair("toolchain", TOOLCHAIN)
        .append_pair("lean", "theorem proof : True := trivial\n")
        .append_pair("exact", &STANDARD.encode(original))
        .append_pair("paper", "")
        .append_pair("locator", "")
        .finish();
    let headers = [same[0], same[1], ("cookie", cookie)];
    let pushed = site
        .req("POST", "/workspace/drafts", &headers, Some(&body))
        .await;
    assert_eq!(pushed.status, StatusCode::SEE_OTHER, "{}", pushed.body);
    let draft = pushed.headers[header::LOCATION].to_str()?;
    assert!(draft.starts_with("/workspace/drafts/"));
    let signed_out = site.get(draft).await;
    assert_eq!(signed_out.status, StatusCode::SEE_OTHER);
    assert_eq!(
        signed_out.headers[header::LOCATION].to_str()?,
        format!(
            "/workspace?draft={}",
            draft.trim_start_matches("/workspace/drafts/")
        )
    );
    let private = site.req("GET", draft, &[("cookie", cookie)], None).await;
    assert_eq!(private.status, StatusCode::OK);
    assert!(private.body.contains("Private draft"));
    assert!(private.body.contains(revision.id()));
    assert!(!private.body.contains("Publish this revision"));

    assert!(native::revoke_token(&db.pool, token_id).await?);
    assert_eq!(
        site.req("GET", draft, &[("cookie", cookie)], None)
            .await
            .status,
        StatusCode::SEE_OTHER
    );
    db.drop().await;
    Ok(())
}

async fn mcp_call(
    app: &common::App,
    token: &str,
    name: &str,
    arguments: Value,
) -> anyhow::Result<Value> {
    let authorization = format!("Bearer {token}");
    let body = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": arguments},
    })
    .to_string();
    let response = app
        .req(
            "POST",
            "/mcp",
            &[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
                ("authorization", &authorization),
            ],
            Some(&body),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.headers[header::CACHE_CONTROL], "no-store");
    let json: Value = serde_json::from_str(&response.body)?;
    Ok(json["result"]["structuredContent"].clone())
}

#[tokio::test]
async fn mcp_uses_the_same_account_and_draft_as_the_native_api() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the native MCP test");
        return Ok(());
    };
    let site = app(&db.pool).await;
    let owner = format!("qed_{}", "a".repeat(64));
    let other = format!("qed_{}", "b".repeat(64));
    let (token, _) =
        native::issue_token(&db.pool, "alice", &qed_core::sha256_hex(owner.as_bytes())).await?;
    native::issue_token(&db.pool, "bob", &qed_core::sha256_hex(other.as_bytes())).await?;
    let revision = qed_source::Revision::new(
        TOOLCHAIN.into(),
        "theorem sample : True := trivial".into(),
        None,
    )?;
    let arguments = json!({"project": "research", "revision": revision});
    let draft = mcp_call(&site, &owner, "push_native_draft", arguments.clone()).await?;
    assert!(draft["id"].is_string(), "{draft}");
    assert_eq!(
        mcp_call(&site, &owner, "push_native_draft", arguments).await?["id"],
        draft["id"]
    );

    let id = json!({"id": draft["id"]});
    let own = mcp_call(&site, &owner, "get_native_draft", id.clone()).await?;
    assert_eq!(own, draft);
    let api = site
        .req(
            "GET",
            draft["status_url"].as_str().expect("status URL"),
            &[("authorization", &format!("Bearer {owner}"))],
            None,
        )
        .await;
    assert_eq!(api.status, StatusCode::OK);
    assert_eq!(serde_json::from_str::<Value>(&api.body)?, draft);

    let candidate: Uuid = serde_json::from_value(draft["id"].clone())?;
    let environment: String =
        sqlx::query_scalar("select id from environments where toolchain = $1 limit 1")
            .bind(TOOLCHAIN)
            .fetch_one(&db.pool)
            .await?;
    let run_id = Uuid::new_v4();
    qed_core::db::runs::create_run(
        &db.pool,
        run_id,
        Some(candidate),
        None,
        "project",
        "qed",
        &environment,
    )
    .await?;
    let run_args = json!({"draft_id": candidate, "run_id": run_id});
    let run = mcp_call(&site, &owner, "get_native_run", run_args.clone()).await?;
    let api_run = site
        .req(
            "GET",
            &format!("/api/v1/native/drafts/{candidate}/runs/{run_id}"),
            &[("authorization", &format!("Bearer {owner}"))],
            None,
        )
        .await;
    assert_eq!(api_run.status, StatusCode::OK);
    assert_eq!(serde_json::from_str::<Value>(&api_run.body)?, run);
    let denied_run = mcp_call(&site, &other, "get_native_run", run_args).await?;
    assert_eq!(denied_run["error"]["code"], "not_found");
    let denied = mcp_call(&site, &other, "get_native_draft", id.clone()).await?;
    assert_eq!(denied["error"]["code"], "not_found", "{denied}");
    let denied = mcp_call(
        &site,
        &other,
        "publish_native_draft",
        json!({"draft_id": draft["id"], "verification_id": Uuid::new_v4()}),
    )
    .await?;
    assert_eq!(denied["error"]["code"], "not_found", "{denied}");

    assert!(native::revoke_token(&db.pool, token).await?);
    let revoked = mcp_call(&site, &owner, "get_native_draft", id).await?;
    assert_eq!(revoked["error"]["code"], "authentication_required");
    db.drop().await;
    Ok(())
}
