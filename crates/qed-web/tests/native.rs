mod common;

use axum::http::{StatusCode, header};
use base64::{Engine, engine::general_purpose::STANDARD};
use qed_core::db::native;
use serde_json::{Value, json};
use uuid::Uuid;

use common::{TOOLCHAIN, app, check_head, fresh_db};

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
    let (draft, _) = native::enqueue_with(
        &db.pool,
        &account,
        "source-project",
        &revision,
        native::Reuse::Never,
    )
    .await?;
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
    // A release lives at its project's address, pinned by `?release=`.
    let proof_path = format!("/alice/source-project/Discovery.fixtureProof?release={release}");

    // Publishing again answers the release: `release_url` keeps the short `/r/` form that released
    // CLIs read back, and `page_url` is the page at the project's address.
    let published = site
        .req(
            "POST",
            &format!("/api/v1/native/drafts/{draft}/publish"),
            &[
                ("authorization", format!("Bearer {token}").as_str()),
                ("content-type", "application/json"),
            ],
            Some(&json!({"verification_id": verification}).to_string()),
        )
        .await;
    assert_eq!(published.status, StatusCode::OK, "{}", published.body);
    let published: Value = serde_json::from_str(&published.body)?;
    assert_eq!(published["id"], release.to_string());
    assert_eq!(
        published["release_url"],
        format!("https://qedsquare.com/r/{release}")
    );
    assert_eq!(
        published["page_url"],
        format!("https://qedsquare.com/alice/source-project?release={release}")
    );

    let result = site
        .get("/explore?q=Discovery.fixtureProof&partial=1")
        .await;
    assert_eq!(result.status, StatusCode::OK);
    assert!(result.body.contains("Published on QED"));
    assert!(result.body.contains(&proof_path));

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
    check_head(&proof_path, &site.get(&proof_path).await, true);
    let release_path = format!("/alice/source-project?release={release}");
    let page = site.get(&release_path).await;
    check_head(&release_path, &page, true);
    assert!(
        page.body.contains(&format!(
            "<link rel=\"canonical\" href=\"https://qedsquare.com{}\"",
            release_path.replace('&', "&amp;")
        )),
        "{release_path} is its own canonical address"
    );
    assert!(page.body.contains(&proof_path.replace('&', "&amp;")));
    // Without `release`, the address shows the latest release; another project's release or a
    // name the release does not list is not found there.
    let latest = site.get("/alice/source-project").await;
    check_head("/alice/source-project", &latest, true);
    assert!(latest.body.contains(&format!("/r/{release}/source.json")));
    for missing in [
        format!("/alice/source-project?release={}", Uuid::nil()),
        "/alice/source-project?release=nope".to_string(),
        format!("/alice/source-project/Nothing.here?release={release}"),
        "/alice/other-project".to_string(),
    ] {
        assert_eq!(
            site.get(&missing).await.status,
            StatusCode::NOT_FOUND,
            "{missing}"
        );
    }

    // The sitemap lists the latest release and each theorem in it, at their pinned addresses.
    assert!(
        site.get("/sitemap.xml")
            .await
            .body
            .contains("https://qedsquare.com/sitemaps/releases-1.xml")
    );
    let shard = site.get("/sitemaps/releases-1.xml").await;
    assert_eq!(shard.status, StatusCode::OK);
    for listed in [&release_path, &proof_path] {
        assert!(
            shard
                .body
                .contains(&format!("<loc>https://qedsquare.com{listed}</loc>")),
            "{listed} in {}",
            shard.body
        );
    }
    assert_eq!(
        site.get("/sitemaps/releases-2.xml").await.status,
        StatusCode::NOT_FOUND
    );

    // Each page has a Markdown copy: `.md` before the query, or `Accept: text/markdown`.
    let release_md = format!("/alice/source-project.md?release={release}");
    let proof_md = format!("/alice/source-project/Discovery.fixtureProof.md?release={release}");
    assert!(page.body.contains(&format!(
        "<link rel=\"alternate\" type=\"text/markdown\" href=\"{release_md}\""
    )));
    for (md, heading) in [
        (release_md.as_str(), "# alice / source-project"),
        (proof_md.as_str(), "# Discovery.fixtureProof"),
    ] {
        let r = site.get(md).await;
        assert_eq!(r.status, StatusCode::OK, "{md}");
        assert_eq!(
            r.headers["content-type"], "text/markdown; charset=utf-8",
            "{md}"
        );
        assert!(r.body.starts_with(heading), "{md}: {}", r.body);
        assert!(r.body.contains("```lean"), "{md}: {}", r.body);
    }
    let accepted = site
        .req("GET", &proof_path, &[("accept", "text/markdown")], None)
        .await;
    assert!(accepted.body.starts_with("# Discovery.fixtureProof"));

    // The theorem records hold no QED release, so by-path names the native tools instead.
    let by_path = site
        .get("/api/v1/theorems/by-path/alice/source-project/Discovery.fixtureProof")
        .await;
    assert_eq!(by_path.status, StatusCode::NOT_FOUND, "{}", by_path.body);
    let error: Value = serde_json::from_str(&by_path.body)?;
    assert!(
        error["error"]["next"]
            .as_str()
            .is_some_and(|n| n.contains(&format!("/api/v1/native/releases/{release}"))),
        "{error}"
    );
    let over_mcp = mcp_call(
        &site,
        &token,
        "get_theorem",
        json!({"path": "/alice/source-project/Discovery.fixtureProof"}),
    )
    .await?;
    assert!(
        over_mcp["error"]["next"]
            .as_str()
            .is_some_and(|n| n.contains("search_native_proofs")),
        "{over_mcp}"
    );

    // The old addresses move there with 308, and the source stays where it was.
    for (old, new) in [
        (format!("/r/{release}"), release_path.clone()),
        (
            format!("/r/{release}/theorems/Discovery.fixtureProof"),
            proof_path.clone(),
        ),
    ] {
        let moved = site.get(&old).await;
        assert_eq!(moved.status, StatusCode::PERMANENT_REDIRECT, "{old}");
        assert_eq!(moved.headers[header::LOCATION], new.as_str(), "{old}");
    }
    let unknown = site.get(&format!("/r/{}", Uuid::nil())).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    let source = site.get(&format!("/r/{release}/source.json")).await;
    assert_eq!(source.status, StatusCode::OK);

    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn the_workspace_uses_the_sign_in_session_and_stays_on_the_qed_origin() -> anyhow::Result<()>
{
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the browser workspace test");
        return Ok(());
    };
    let site = app(&db.pool).await;

    // Signed out, the workspace sends people to sign in and back.
    let anon = site.get("/workspace").await;
    assert_eq!(anon.status, StatusCode::OK);
    assert!(anon.body.contains("href=\"/auth?next=/workspace\""));
    let auth = site.get("/auth?next=/workspace").await;
    let next = auth.headers[header::SET_COOKIE].to_str()?;
    assert!(next.starts_with("__Host-qed-next=/workspace"), "{next}");

    let alice: uuid::Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', 'qed:alice', 'Alice') returning id",
    )
    .fetch_one(&db.pool)
    .await?;
    let secret = "ab".repeat(32);
    let session = qed_core::sha256_hex(secret.as_bytes());
    qed_core::db::signin::start_session(
        &db.pool,
        alice,
        &qed_core::sha256_hex(b"x"),
        &session,
        None,
    )
    .await?;
    let cookie = format!("__Host-qed-workspace={secret}");
    let workspace = site
        .req("GET", "/workspace", &[("cookie", &cookie)], None)
        .await;
    assert_eq!(workspace.status, StatusCode::OK);
    assert!(workspace.body.contains("Published as @alice / name"));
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
    let wrong = site
        .req(
            "POST",
            "/workspace/drafts",
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("origin", "https://example.test"),
                ("cookie", &cookie),
            ],
            Some(&body),
        )
        .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    let headers = [
        ("content-type", "application/x-www-form-urlencoded"),
        ("origin", "https://qedsquare.com"),
        ("cookie", cookie.as_str()),
    ];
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
        "/auth?next=/workspace"
    );
    let private = site.req("GET", draft, &[("cookie", &cookie)], None).await;
    assert_eq!(private.status, StatusCode::OK);
    assert!(private.body.contains("Private draft"));
    assert!(private.body.contains("@alice / research"));
    assert!(private.body.contains(revision.id()));
    assert!(!private.body.contains("Publish this revision"));

    // A worker verified it under the current verifier: the same revision in another project is
    // answered from that verification, says so, and offers no publication but a run of its own.
    use qed_core::db::input_cache as cache;
    let prefix = cache::prefix(
        &json!({"binary_sha256": "v1"}),
        &json!({"descriptor_sha256": "e"}),
        cache::Request::Source { course: false },
    )?;
    cache::publish_routes(
        &db.pool,
        "w",
        &"a".repeat(64),
        &[(cache::source_route(TOOLCHAIN, false), prefix.clone())].into(),
    )
    .await?;
    let first: uuid::Uuid = draft.trim_start_matches("/workspace/drafts/").parse()?;
    let mut tx = db.pool.begin().await?;
    let verification: uuid::Uuid = sqlx::query_scalar(
        "insert into verifications (candidate_id, verifier_version, started_at, finished_at,
                                    result, attestation, attestation_sha256)
         values ($1, 'test', now(), now(), 'pass', '{}', repeat('c', 64)) returning id",
    )
    .bind(first)
    .fetch_one(&mut *tx)
    .await?;
    let key = cache::key(&prefix, &cache::source_input(revision.id())?)?;
    cache::supersede(&mut tx, first).await?;
    assert!(cache::record(&mut tx, verification, &key).await?);
    sqlx::query("update candidates set state = 'verified' where id = $1")
        .bind(first)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let again = body.replace("project=research", "project=teaching");
    let pushed = site
        .req("POST", "/workspace/drafts", &headers, Some(&again))
        .await;
    assert_eq!(pushed.status, StatusCode::SEE_OTHER, "{}", pushed.body);
    let reused = pushed.headers[header::LOCATION].to_str()?.to_string();
    let page = site.req("GET", &reused, &[("cookie", &cookie)], None).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Answered from an earlier verification"));
    assert!(page.body.contains(&verification.to_string()));
    assert!(page.body.contains("Run it again"));
    assert!(!page.body.contains("Publish this revision"));
    let fresh = format!("{reused}/fresh");
    let foreign = site
        .req(
            "POST",
            &fresh,
            &[("origin", "https://example.test"), ("cookie", &cookie)],
            None,
        )
        .await;
    assert_eq!(foreign.status, StatusCode::FORBIDDEN);
    let ran = site
        .req(
            "POST",
            &fresh,
            &[("origin", "https://qedsquare.com"), ("cookie", &cookie)],
            None,
        )
        .await;
    assert_eq!(ran.status, StatusCode::SEE_OTHER, "{}", ran.body);
    assert_eq!(ran.headers[header::LOCATION].to_str()?, reused);
    let page = site.req("GET", &reused, &[("cookie", &cookie)], None).await;
    assert!(page.body.contains("Waiting for a worker."), "{}", page.body);
    assert!(!page.body.contains("Run it again"));
    let id = reused.trim_start_matches("/workspace/drafts/");
    let jobs: i64 = sqlx::query_scalar(
        "select count(*) from jobs where idempotency_key = 'verify:' || $1 || ':native'",
    )
    .bind(id)
    .fetch_one(&db.pool)
    .await?;
    assert_eq!(jobs, 1);
    db.drop().await;
    Ok(())
}

/// Over the API and MCP, a revision QED verified already is answered from that verification, and
/// `?fresh=true` or `fresh: true` runs it: a new draft runs, and a draft that was answered gets a
/// run of its own (docs/verification.md, "Identical inputs").
#[tokio::test]
async fn the_api_and_mcp_answer_identical_revisions_and_run_fresh_ones() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the native API test");
        return Ok(());
    };
    let site = app(&db.pool).await;
    let owner = format!("qed_{}", "a".repeat(64));
    native::issue_token(&db.pool, "alice", &qed_core::sha256_hex(owner.as_bytes())).await?;
    let authorization = format!("Bearer {owner}");
    let headers = [
        ("authorization", authorization.as_str()),
        ("content-type", "application/json"),
    ];
    let revision = qed_source::Revision::new(
        TOOLCHAIN.into(),
        "theorem proof : True := trivial".into(),
        None,
    )?;
    let body = serde_json::to_string(&revision)?;
    let push =
        |project: &str, query: &str| format!("/api/v1/native/projects/{project}/drafts{query}");
    let jobs = |id: Value| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "select count(*) from jobs where idempotency_key = 'verify:' || $1 || ':native'",
            )
            .bind(id.as_str().unwrap_or_default().to_string())
            .fetch_one(&pool)
            .await
        }
    };

    let first = site
        .req("POST", &push("research", ""), &headers, Some(&body))
        .await;
    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.body);
    let first: Uuid =
        serde_json::from_value(serde_json::from_str::<Value>(&first.body)?["id"].clone())?;

    // A worker verifies it under the verifier every live worker names.
    use qed_core::db::input_cache as cache;
    let prefix = cache::prefix(
        &json!({"binary_sha256": "v1"}),
        &json!({"descriptor_sha256": "e"}),
        cache::Request::Source { course: false },
    )?;
    cache::publish_routes(
        &db.pool,
        "w",
        &"a".repeat(64),
        &[(cache::source_route(TOOLCHAIN, false), prefix.clone())].into(),
    )
    .await?;
    let mut tx = db.pool.begin().await?;
    let verification: Uuid = sqlx::query_scalar(
        "insert into verifications (candidate_id, verifier_version, started_at, finished_at,
                                    result, attestation, attestation_sha256)
         values ($1, 'test', now(), now(), 'pass', '{}', repeat('c', 64)) returning id",
    )
    .bind(first)
    .fetch_one(&mut *tx)
    .await?;
    let key = cache::key(&prefix, &cache::source_input(revision.id())?)?;
    cache::supersede(&mut tx, first).await?;
    assert!(cache::record(&mut tx, verification, &key).await?);
    sqlx::query("update candidates set state = 'verified' where id = $1")
        .bind(first)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    // The same revision in another project is answered at once: 201, and no job.
    let answered = site
        .req("POST", &push("teaching", ""), &headers, Some(&body))
        .await;
    assert_eq!(answered.status, StatusCode::CREATED, "{}", answered.body);
    let answered: Value = serde_json::from_str(&answered.body)?;
    assert_eq!(answered["state"], "verified");
    assert_eq!(
        answered["reused_from"]["verification_id"],
        verification.to_string()
    );
    assert_eq!(jobs(answered["id"].clone()).await?, 0);

    // `?fresh=true` runs it in a third project: 202, and its job.
    let fresh = site
        .req(
            "POST",
            &push("reading", "?fresh=true"),
            &headers,
            Some(&body),
        )
        .await;
    assert_eq!(fresh.status, StatusCode::ACCEPTED, "{}", fresh.body);
    let fresh: Value = serde_json::from_str(&fresh.body)?;
    assert_eq!(fresh["state"], "queued");
    assert!(fresh["reused_from"].is_null(), "{fresh}");
    assert_eq!(jobs(fresh["id"].clone()).await?, 1);

    // And gives the answered draft a run of its own: the same draft (200), queued, with its job.
    let again = site
        .req(
            "POST",
            &push("teaching", "?fresh=true"),
            &headers,
            Some(&body),
        )
        .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    let again: Value = serde_json::from_str(&again.body)?;
    assert_eq!(again["id"], answered["id"]);
    assert_eq!(again["state"], "queued");
    assert!(again["reused_from"].is_null(), "{again}");
    assert_eq!(jobs(again["id"].clone()).await?, 1);

    // MCP answers the same way, and `fresh: true` gives the answered draft its run.
    let arguments = json!({"project": "notes", "revision": revision});
    let mcp = mcp_call(&site, &owner, "push_native_draft", arguments).await?;
    assert_eq!(mcp["state"], "verified", "{mcp}");
    assert_eq!(
        mcp["reused_from"]["verification_id"],
        verification.to_string()
    );
    assert_eq!(jobs(mcp["id"].clone()).await?, 0);
    let arguments = json!({"project": "notes", "revision": revision, "fresh": true});
    let mcp_fresh = mcp_call(&site, &owner, "push_native_draft", arguments).await?;
    assert_eq!(mcp_fresh["id"], mcp["id"]);
    assert_eq!(mcp_fresh["state"], "queued");
    assert!(mcp_fresh["reused_from"].is_null(), "{mcp_fresh}");
    assert_eq!(jobs(mcp["id"].clone()).await?, 1);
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

#[tokio::test]
async fn an_unserved_release_is_told_what_happens_and_where_to_look() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the native API test");
        return Ok(());
    };
    let site = app(&db.pool).await;
    let token = format!("qed_{}", "c".repeat(64));
    native::issue_token(&db.pool, "carol", &qed_core::sha256_hex(token.as_bytes())).await?;
    let auth = format!("Bearer {token}");
    let headers = [
        ("authorization", auth.as_str()),
        ("content-type", "application/json"),
    ];
    let revision = qed_source::Revision::new(
        "leanprover/lean4:v4.99.0".into(),
        "theorem proof : True := trivial".into(),
        None,
    )?;
    let body = serde_json::to_string(&revision)?;
    let refused = site
        .req(
            "POST",
            "/api/v1/native/projects/research/drafts",
            &headers,
            Some(&body),
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    let error: Value = serde_json::from_str(&refused.body)?;
    let error = &error["error"];
    assert_eq!(error["code"], "unsupported_toolchain");
    assert_eq!(
        error["message"],
        "QED does not check Lean 4.99.0 yet. QED recorded your request."
    );
    assert_eq!(
        error["next"],
        "See https://qedsquare.com/toolchains for the releases QED checks. A release is wanted when 3 accounts at least 7 days old ask for it within 180 days."
    );
    Ok(())
}
