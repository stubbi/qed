//! A private record is in the log by its hashes and nowhere else: no page, list, search, API
//! answer, MCP tool, sitemap, feed, export or DOI shows it. The engine writes `visibility` on
//! projects, builds, candidates, verifications and theorems (migration 0002).

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::Value;

const PRIVATE_PROJECT: &str = "hidden-lab";
const IN_PRIVATE_PROJECT: &str = "Hidden.secret_theorem";
const PRIVATE_IN_PUBLIC: &str = "Nat.hidden_private_lemma";

struct Private {
    verifications: Vec<uuid::Uuid>,
    seqs: Vec<i64>,
    doi: String,
}

/// A private project with a verified theorem, and a private verified theorem in Mathlib, each
/// with a private verification and its log entry.
async fn add_private_records(pool: &sqlx::PgPool) -> Private {
    let project: uuid::Uuid = sqlx::query_scalar(
        "insert into projects (slug, source_id, name, repo_url, fields, visibility)
         values ($1, 'submissions', 'Hidden lab', 'https://example.org/hidden-lab', '{mathematics}', 'private')
         returning id",
    )
    .bind(PRIVATE_PROJECT)
    .fetch_one(pool)
    .await
    .expect("private project");
    let mathlib: uuid::Uuid = sqlx::query_scalar("select id from projects where slug = 'mathlib'")
        .fetch_one(pool)
        .await
        .expect("mathlib");
    let mut out = Private {
        verifications: vec![],
        seqs: vec![],
        doi: String::new(),
    };
    for (i, (project_id, slug, name)) in [
        (
            project,
            format!("{PRIVATE_PROJECT}/{IN_PRIVATE_PROJECT}"),
            IN_PRIVATE_PROJECT,
        ),
        (
            mathlib,
            format!("mathlib/{PRIVATE_IN_PUBLIC}"),
            PRIVATE_IN_PUBLIC,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let attestation = format!("{:064x}", 0xa11ce + i);
        let v: uuid::Uuid = sqlx::query_scalar(
            "insert into verifications (verifier_version, started_at, finished_at, result, attestation,
                                        attestation_sha256, kind, visibility)
             values ('qed-verify test', now(), now(), 'pass', '{}', $1, 'project', 'private') returning id",
        )
        .bind(&attestation)
        .fetch_one(pool)
        .await
        .expect("private verification");
        let d: uuid::Uuid = sqlx::query_scalar(
            "insert into declarations (verification_id, name, kind, module, type_text, type_sha256, axioms)
             values ($1, $2, 'theorem', 'Mathlib.Data.Nat.Hidden', '∀ (n : ℕ), n + 0 = n', $3, '{}') returning id",
        )
        .bind(v)
        .bind(name)
        .bind(format!("{:064x}", 0xbeef + i))
        .fetch_one(pool)
        .await
        .expect("private declaration");
        let t: uuid::Uuid = sqlx::query_scalar(
            "insert into theorems (project_id, name, slug, title, fields, latest_declaration_id,
                                   latest_verification_id, status, first_verified_at, last_verified_at,
                                   search, visibility)
             values ($1, $2, $3, 'A secret result', '{mathematics,mathematics/number-theory}', $4, $5,
                     'verified', now(), now(), to_tsvector('simple', replace($2, '.', ' ') || ' secret'), 'private')
             returning id",
        )
        .bind(project_id)
        .bind(name)
        .bind(&slug)
        .bind(d)
        .bind(v)
        .fetch_one(pool)
        .await
        .expect("private theorem");
        let (seq, prev): (i64, String) = sqlx::query_as(
            "select coalesce(max(seq), 0) + 1,
                    coalesce((select entry_sha256 from log_entries order by seq desc limit 1), repeat('0', 64))
             from log_entries",
        )
        .fetch_one(pool)
        .await
        .expect("log position");
        sqlx::query(
            "insert into log_entries (seq, prev, verification_id, attestation_sha256, entry_sha256)
             values ($1, $2, $3, $4, $5)",
        )
        .bind(seq)
        .bind(prev)
        .bind(v)
        .bind(&attestation)
        .bind(format!("{:064x}", 0xe17 + i))
        .execute(pool)
        .await
        .expect("log entry");
        if i == 0 {
            out.doi = "10.82995/qed.2612.h1dd3".into();
            sqlx::query(
                "insert into dois (id, doi, entry_kind, entry_id, subject, state, next_attempt_at,
                                   reserved_at, registered_at, updated_at)
                 values (gen_random_uuid(), $1, 'theorem', $2, $3, 'registered', now(), now(), now(), now())",
            )
            .bind(&out.doi)
            .bind(t)
            .bind(format!("{:064x}", 0x5ec + i))
            .execute(pool)
            .await
            .expect("doi");
        }
        out.verifications.push(v);
        out.seqs.push(seq);
    }
    qed_core::read::stats::refresh(pool)
        .await
        .expect("refresh the summary views");
    out
}

/// What only the private records hold. A request may echo the names it asked for, so the check
/// looks for the title, the project's display name, the statement's hash and, where the request
/// did not name it, the verification id.
fn assert_absent(what: &str, body: &str, p: &Private, ids: bool) {
    let hashes: Vec<String> = (0..2).map(|i| format!("{:064x}", 0xbeef + i)).collect();
    for needle in ["A secret result", "Hidden lab"]
        .into_iter()
        .chain(hashes.iter().map(String::as_str))
    {
        assert!(!body.contains(needle), "{what} shows {needle}");
    }
    if ids {
        for v in &p.verifications {
            assert!(
                !body.contains(&v.to_string()),
                "{what} shows verification {v}"
            );
        }
    }
}

/// Lists must not link to the private theorems or project, at their addresses or the old ones.
fn assert_unlinked(what: &str, body: &str) {
    for needle in [
        "/p/hidden-lab",
        "/leanprover-community/mathlib4/Nat.hidden_private_lemma",
        "/t/hidden-lab/",
        "/t/mathlib/Nat.hidden_private_lemma",
    ] {
        assert!(!body.contains(needle), "{what} links to {needle}");
    }
}

async fn mcp_call(a: &App, tool: &str, arguments: Value) -> String {
    let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": tool, "arguments": arguments}});
    let r = a
        .req(
            "POST",
            "/mcp",
            &[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
                ("mcp-protocol-version", "2025-06-18"),
            ],
            Some(&body.to_string()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{tool}: {}", r.body);
    r.body
}

#[tokio::test]
async fn private_records_appear_nowhere() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let p = add_private_records(&db.pool).await;
    let address: String = sqlx::query_scalar("select address from projects where slug = $1")
        .bind(PRIVATE_PROJECT)
        .fetch_one(&db.pool)
        .await
        .expect("address");
    assert_eq!(
        address, "p/hidden-lab",
        "the address assert_unlinked looks for"
    );

    for path in [
        format!("/p/{PRIVATE_PROJECT}/{IN_PRIVATE_PROJECT}"),
        format!("/leanprover-community/mathlib4/{PRIVATE_IN_PUBLIC}"),
        format!("/t/{PRIVATE_PROJECT}/{IN_PRIVATE_PROJECT}"),
        format!("/t/mathlib/{PRIVATE_IN_PUBLIC}"),
        format!("/runs/{}", p.verifications[0]),
        format!("/runs/{}", p.verifications[1]),
        format!("/runs/{}/attestation.json", p.verifications[0]),
        format!("/api/v1/theorems/{PRIVATE_PROJECT}/{IN_PRIVATE_PROJECT}"),
        format!("/api/v1/theorems/mathlib/{PRIVATE_IN_PUBLIC}"),
        format!("/api/v1/verifications/{}", p.verifications[1]),
        format!("/doi/{}", p.doi),
    ] {
        let r = a.get(&path).await;
        assert_eq!(
            r.status,
            StatusCode::NOT_FOUND,
            "{path} answered {}",
            r.status
        );
        assert_absent(&path, &r.body, &p, false);
    }

    let mut pages = vec![
        "/".to_string(),
        "/leanprover-community".into(),
        "/leanprover-community.md".into(),
        "/explore".into(),
        "/explore?q=secret".into(),
        "/explore?sort=used".into(),
        format!("/explore?q={IN_PRIVATE_PROJECT}"),
        format!("/explore?q={PRIVATE_IN_PUBLIC}&partial=1"),
        "/search?mode=statement&statement=%E2%88%80+%28n+%3A+%E2%84%95%29%2C+n+%2B+0+%3D+n".into(),
        "/feed.xml".into(),
        "/data/theorems.jsonl".into(),
        "/data/log.jsonl".into(),
        "/llms.txt".into(),
        "/api/v1/theorems".into(),
        "/api/v1/theorems?q=secret".into(),
        format!("/api/v1/theorems?q={PRIVATE_IN_PUBLIC}"),
        "/api/v1/status".into(),
        "/connect".into(),
        "/api/v1/statements/find?statement=%E2%88%80+%28n+%3A+%E2%84%95%29%2C+n+%2B+0+%3D+n".into(),
        "/api/v1/log/entries".into(),
        "/sitemap.xml".into(),
    ];
    for seq in &p.seqs {
        pages.push(format!("/api/v1/log/entries/{seq}"));
    }
    let index = a.get("/sitemap.xml").await;
    pages.extend(
        links(&index.body, "https://qedsquare.com/sitemaps/")
            .into_iter()
            .map(|u| u.trim_start_matches("https://qedsquare.com").to_string()),
    );
    for path in &pages {
        let r = a.get(path).await;
        assert!(
            r.status.is_success(),
            "{path} answered {}: {}",
            r.status,
            r.body
        );
        assert_absent(path, &r.body, &p, true);
        assert_unlinked(path, &r.body);
    }

    // The log keeps the private entries, by their hashes.
    for seq in &p.seqs {
        let r = a.get(&format!("/api/v1/log/entries/{seq}")).await;
        let v: Value = serde_json::from_str(&r.body).expect("json");
        assert_eq!(v["result"], "private", "{}", r.body);
        assert!(v["verification_id"].is_null(), "{}", r.body);
        assert_eq!(v["entry_sha256"].as_str().map(str::len), Some(64));
    }

    let badge = a
        .get(&format!(
            "/badge/{PRIVATE_PROJECT}/{IN_PRIVATE_PROJECT}.svg"
        ))
        .await;
    assert!(
        badge.body.contains("QED: not verified"),
        "the badge of a private theorem: {}",
        badge.body
    );

    for (tool, args) in [
        ("search_theorems", serde_json::json!({"query": "secret"})),
        (
            "search_theorems",
            serde_json::json!({"query": PRIVATE_IN_PUBLIC}),
        ),
        (
            "get_theorem",
            serde_json::json!({"project": PRIVATE_PROJECT, "name": IN_PRIVATE_PROJECT}),
        ),
        (
            "get_theorem",
            serde_json::json!({"project": "mathlib", "name": PRIVATE_IN_PUBLIC}),
        ),
        (
            "find_statement",
            serde_json::json!({"statement": "∀ (n : ℕ), n + 0 = n"}),
        ),
        (
            "get_verification",
            serde_json::json!({"id": p.verifications[0].to_string()}),
        ),
        ("search_theorems", serde_json::json!({"limit": 50})),
    ] {
        let body = mcp_call(&a, tool, args.clone()).await;
        let ids = tool != "get_verification";
        assert_absent(&format!("MCP {tool} {args}"), &body, &p, ids);
        if tool.starts_with("get_") {
            assert!(
                body.contains("not_found") || body.contains("isError"),
                "MCP {tool} found a private record: {body}"
            );
        }
    }
    db.drop().await;
}
